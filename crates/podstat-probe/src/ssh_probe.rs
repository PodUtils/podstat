// SPDX-License-Identifier: 0BSD
//! Reachability prober invoking `podssh` under a strict timeout.

use crate::config::PodsshTargetConfig;
use podstat_schema::prober::TargetProbeResult;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::Instant;

const MAX_CAPTURED_OUTPUT: usize = 4096;
const MAX_ERROR_SNIPPET: usize = 200;

/// Runs a configured `podssh` target probe and kills the child on timeout.
pub async fn probe_podssh_target(
    target: &PodsshTargetConfig,
    vantage: &str,
    default_timeout_ms: u64,
    now_s: i64,
) -> TargetProbeResult {
    let host = target.host.trim();
    if host.is_empty() || host.starts_with('-') {
        return TargetProbeResult {
            target: target.name.clone(),
            kind: "podssh".to_string(),
            vantage: vantage.to_string(),
            ok: false,
            rtt_ms: 0,
            status_code: None,
            error: Some("invalid podssh host: must be non-empty and must not start with '-'".to_string()),
            ts_s: now_s,
        };
    }

    let timeout_ms = target.timeout_ms.unwrap_or(default_timeout_ms).max(1);
    let timeout = Duration::from_millis(timeout_ms);
    let binary = target.effective_binary();
    let args = build_args(target);
    let started = Instant::now();

    let mut cmd = Command::new(binary);
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return TargetProbeResult {
                target: target.name.clone(),
                kind: "podssh".to_string(),
                vantage: vantage.to_string(),
                ok: false,
                rtt_ms: elapsed_ms(started),
                status_code: None,
                error: Some(format!("spawn {binary} failed: {err}")),
                ts_s: now_s,
            };
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let wait_res = tokio::time::timeout(timeout, async {
        tokio::join!(child.wait(), read_bounded(stdout_pipe), read_bounded(stderr_pipe),)
    })
    .await;

    let rtt_ms = elapsed_ms(started);

    match wait_res {
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            TargetProbeResult {
                target: target.name.clone(),
                kind: "podssh".to_string(),
                vantage: vantage.to_string(),
                ok: false,
                rtt_ms,
                status_code: None,
                error: Some(format!("{binary} timed out after {timeout_ms} ms")),
                ts_s: now_s,
            }
        }
        Ok((Err(err), _, _)) => TargetProbeResult {
            target: target.name.clone(),
            kind: "podssh".to_string(),
            vantage: vantage.to_string(),
            ok: false,
            rtt_ms,
            status_code: None,
            error: Some(format!("wait for {binary} failed: {err}")),
            ts_s: now_s,
        },
        Ok((Ok(status), stdout_bytes, stderr_bytes)) => {
            if status.success() {
                TargetProbeResult {
                    target: target.name.clone(),
                    kind: "podssh".to_string(),
                    vantage: vantage.to_string(),
                    ok: true,
                    rtt_ms,
                    status_code: None,
                    error: None,
                    ts_s: now_s,
                }
            } else {
                let detail = summarize_failure(binary, status.code(), &stderr_bytes, &stdout_bytes);
                TargetProbeResult {
                    target: target.name.clone(),
                    kind: "podssh".to_string(),
                    vantage: vantage.to_string(),
                    ok: false,
                    rtt_ms,
                    status_code: None,
                    error: Some(detail),
                    ts_s: now_s,
                }
            }
        }
    }
}

fn build_args(target: &PodsshTargetConfig) -> Vec<String> {
    if !target.args.is_empty() {
        return target.args.clone();
    }
    let mut args = Vec::new();
    if let Some(port) = target.port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args.push(target.host.trim().to_string());
    args.push("true".to_string());
    args
}

async fn read_bounded<R>(pipe: Option<R>) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut pipe) = pipe else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < MAX_CAPTURED_OUTPUT {
                    let take = (MAX_CAPTURED_OUTPUT - kept.len()).min(n);
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    kept
}

fn summarize_failure(binary: &str, code: Option<i32>, stderr_bytes: &[u8], stdout_bytes: &[u8]) -> String {
    let status_text = match code {
        Some(c) => format!("{binary} exited with status {c}"),
        None => format!("{binary} terminated by signal"),
    };
    let raw = if !stderr_bytes.is_empty() { stderr_bytes } else { stdout_bytes };
    let text = String::from_utf8_lossy(raw);
    let snippet = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    if snippet.is_empty() {
        return status_text;
    }
    let clipped: String = snippet.chars().take(MAX_ERROR_SNIPPET).collect();
    format!("{status_text}: {clipped}")
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
