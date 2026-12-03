// SPDX-License-Identifier: 0BSD
//! Minimal pure-Rust async SMTP client with optional STARTTLS and AUTH PLAIN.

use crate::config::SmtpSinkConfig;
use pod_tls::{Context as TlsContext, Trust};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::Instant;

const MAX_SMTP_LINE: usize = 4096;
const MAX_REPLY_LINES: usize = 64;
const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Sends one UTF-8 plain-text email using environment variables for credentials.
pub async fn send_smtp_mail(
    cfg: &SmtpSinkConfig,
    subject: &str,
    body: &str,
    tls_context: &TlsContext,
    timeout: Duration,
) -> Result<(), String> {
    send_smtp_mail_with_env(cfg, subject, body, tls_context, timeout, &|k| std::env::var(k).ok()).await
}

/// Sends one UTF-8 plain-text email using a caller-supplied environment lookup.
pub async fn send_smtp_mail_with_env<F>(
    cfg: &SmtpSinkConfig,
    subject: &str,
    body: &str,
    tls_context: &TlsContext,
    timeout: Duration,
    env_get: &F,
) -> Result<(), String>
where
    F: Fn(&str) -> Option<String>,
{
    validate_config(cfg, subject)?;
    let creds = resolve_credentials(cfg, env_get)?;
    let deadline = Instant::now() + timeout.max(Duration::from_millis(1));
    let addr = (cfg.host.as_str(), cfg.port);

    let tcp = tokio::time::timeout_at(deadline, TcpStream::connect(addr))
        .await
        .map_err(|_| format!("SMTP connect {}:{} timed out", cfg.host, cfg.port))?
        .map_err(|e| format!("SMTP connect {}:{}: {e}", cfg.host, cfg.port))?;

    let mut reader = BufReader::new(tcp);
    expect_code(&mut reader, deadline, &[220], "greeting").await?;
    send_cmd(&mut reader, deadline, "EHLO podstat\r\n").await?;
    expect_code(&mut reader, deadline, &[250], "EHLO").await?;

    if cfg.use_starttls {
        send_cmd(&mut reader, deadline, "STARTTLS\r\n").await?;
        expect_code(&mut reader, deadline, &[220], "STARTTLS").await?;
        let tcp = reader.into_inner();
        let remaining = remaining_budget(deadline)?;
        let tls = tls_context
            .tls_over(tcp, &cfg.host, &Trust::Default, remaining)
            .await
            .map_err(|e| format!("SMTP STARTTLS {}: {}", cfg.host, e.chain()))?;
        let mut tls_reader = BufReader::new(tls);
        send_cmd(&mut tls_reader, deadline, "EHLO podstat\r\n").await?;
        expect_code(&mut tls_reader, deadline, &[250], "EHLO after STARTTLS").await?;
        finish_session(&mut tls_reader, cfg, subject, body, deadline, creds.as_ref()).await
    } else {
        finish_session(&mut reader, cfg, subject, body, deadline, creds.as_ref()).await
    }
}

async fn finish_session<S>(
    reader: &mut BufReader<S>,
    cfg: &SmtpSinkConfig,
    subject: &str,
    body: &str,
    deadline: Instant,
    creds: Option<&(String, String)>,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some((user, pass)) = creds {
        let mut raw = Vec::with_capacity(user.len() + pass.len() + 2);
        raw.push(0);
        raw.extend_from_slice(user.as_bytes());
        raw.push(0);
        raw.extend_from_slice(pass.as_bytes());
        let encoded = encode_base64(&raw);
        let cmd = format!("AUTH PLAIN {encoded}\r\n");
        send_cmd(reader, deadline, &cmd).await?;
        expect_code(reader, deadline, &[235], "AUTH PLAIN").await?;
    }

    let mail_from = format!("MAIL FROM:<{}>\r\n", cfg.from);
    send_cmd(reader, deadline, &mail_from).await?;
    expect_code(reader, deadline, &[250], "MAIL FROM").await?;

    for rcpt in &cfg.to {
        let rcpt_cmd = format!("RCPT TO:<{rcpt}>\r\n");
        send_cmd(reader, deadline, &rcpt_cmd).await?;
        expect_code(reader, deadline, &[250, 251], "RCPT TO").await?;
    }

    send_cmd(reader, deadline, "DATA\r\n").await?;
    expect_code(reader, deadline, &[354], "DATA").await?;

    let message = format_rfc5322_message(&cfg.from, &cfg.to, subject, body);
    send_cmd(reader, deadline, &message).await?;
    expect_code(reader, deadline, &[250], "DATA end").await?;

    let _ = send_cmd(reader, deadline, "QUIT\r\n").await;
    let _ = read_reply(reader, deadline).await;
    Ok(())
}

pub(crate) fn validate_config(cfg: &SmtpSinkConfig, subject: &str) -> Result<(), String> {
    if cfg.host.is_empty() || has_invalid_host_char(&cfg.host) {
        return Err("SMTP host is empty or contains invalid characters".to_string());
    }
    if cfg.from.is_empty() || has_invalid_envelope_char(&cfg.from) {
        return Err("SMTP from address is empty or contains invalid characters".to_string());
    }
    if cfg.to.is_empty() {
        return Err("SMTP recipient list is empty".to_string());
    }
    for rcpt in &cfg.to {
        if rcpt.is_empty() || has_invalid_envelope_char(rcpt) {
            return Err("SMTP recipient is empty or contains invalid characters".to_string());
        }
    }
    if subject.bytes().any(|b| b.is_ascii_control()) {
        return Err("SMTP subject contains control characters".to_string());
    }
    Ok(())
}

fn has_invalid_host_char(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_control() || c.is_whitespace())
}

fn has_invalid_envelope_char(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_control() || c.is_whitespace() || matches!(c, '<' | '>'))
}

pub(crate) fn resolve_credentials<F>(cfg: &SmtpSinkConfig, env_get: &F) -> Result<Option<(String, String)>, String>
where
    F: Fn(&str) -> Option<String>,
{
    match (&cfg.username_env, &cfg.password_env) {
        (None, None) => Ok(None),
        (Some(u_var), Some(p_var)) => {
            let user =
                env_get(u_var).filter(|v| !v.is_empty()).ok_or_else(|| format!("SMTP env var {u_var} is not set"))?;
            let pass =
                env_get(p_var).filter(|v| !v.is_empty()).ok_or_else(|| format!("SMTP env var {p_var} is not set"))?;
            if user.contains('\0') || pass.contains('\0') {
                return Err("SMTP credentials must not contain NUL bytes".to_string());
            }
            Ok(Some((user, pass)))
        }
        _ => Err("SMTP auth requires both username_env and password_env".to_string()),
    }
}

pub(crate) fn format_rfc5322_message(from: &str, to: &[String], subject: &str, body: &str) -> String {
    let mut out = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {subject}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n",
        to.join(", ")
    );
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(BASE64_TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn remaining_budget(deadline: Instant) -> Result<Duration, String> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err("SMTP session timed out".to_string());
    }
    Ok(rem)
}

async fn send_cmd<S>(reader: &mut BufReader<S>, deadline: Instant, data: &str) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout_at(deadline, async {
        let stream = reader.get_mut();
        stream.write_all(data.as_bytes()).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| "SMTP write timed out".to_string())?
    .map_err(|e| format!("SMTP write failed: {e}"))
}

async fn expect_code<S>(
    reader: &mut BufReader<S>,
    deadline: Instant,
    expected: &[u16],
    step: &str,
) -> Result<(), String>
where
    S: AsyncRead + Unpin,
{
    let (code, line) = read_reply(reader, deadline).await?;
    if expected.contains(&code) { Ok(()) } else { Err(format!("SMTP {step} refused with {code}: {line}")) }
}

async fn read_reply<S>(reader: &mut BufReader<S>, deadline: Instant) -> Result<(u16, String), String>
where
    S: AsyncRead + Unpin,
{
    for _ in 0..MAX_REPLY_LINES {
        let line = read_bounded_line(reader, deadline).await?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 3 {
            return Err(format!("SMTP reply too short: {trimmed:?}"));
        }
        let code: u16 = trimmed[..3].parse().map_err(|_| format!("SMTP reply invalid code: {trimmed:?}"))?;
        let sep = trimmed.as_bytes().get(3).copied();
        if sep != Some(b'-') {
            return Ok((code, trimmed.to_string()));
        }
    }
    Err("SMTP reply exceeded line limit".to_string())
}

async fn read_bounded_line<S>(reader: &mut BufReader<S>, deadline: Instant) -> Result<String, String>
where
    S: AsyncRead + Unpin,
{
    let mut bytes = Vec::new();
    tokio::time::timeout_at(deadline, async {
        loop {
            let buf = reader.fill_buf().await?;
            if buf.is_empty() {
                if bytes.is_empty() {
                    return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "connection closed"));
                }
                break;
            }
            if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if bytes.len() + take > MAX_SMTP_LINE {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "SMTP reply line too long"));
                }
                bytes.extend_from_slice(&buf[..take]);
                reader.consume(take);
                break;
            }
            if bytes.len() + buf.len() > MAX_SMTP_LINE {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "SMTP reply line too long"));
            }
            let len = buf.len();
            bytes.extend_from_slice(buf);
            reader.consume(len);
        }
        Ok(())
    })
    .await
    .map_err(|_| "SMTP read timed out".to_string())?
    .map_err(|e| format!("SMTP read failed: {e}"))?;

    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
