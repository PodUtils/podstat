// SPDX-License-Identifier: 0BSD
//! Offline loopback servers and fixtures for `podstat-probe` tests.

use crate::config::{AlertSinksConfig, ProbeConfig};
use pod_proxy::http::read_request;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Scoped temporary directory removed on drop.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("podstat-probe-{label}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Builds a baseline `ProbeConfig` for test scenarios.
pub(crate) fn base_config(vantage: &str) -> ProbeConfig {
    ProbeConfig {
        vantage: vantage.to_string(),
        open_after_failures: 3,
        close_after_ok: 1,
        timeout_ms: 2_000,
        https_targets: Vec::new(),
        podssh_targets: Vec::new(),
        heartbeats: Vec::new(),
        peer_vantages: Vec::new(),
        sinks: AlertSinksConfig::default(),
    }
}

/// Recorded HTTP request seen by a fake loopback server.
#[derive(Debug, Clone)]
pub(crate) struct RecordedHttpRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

/// Loopback HTTP server with dynamically updatable status code and body.
pub(crate) struct FakeHttpTarget {
    pub addr: SocketAddr,
    state: Arc<Mutex<(u16, String)>>,
    task: JoinHandle<()>,
}

impl FakeHttpTarget {
    pub async fn start(status: u16, body: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake target");
        let addr = listener.local_addr().expect("fake target addr");
        let state = Arc::new(Mutex::new((status, body.to_string())));
        let st = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let st = st.clone();
                tokio::spawn(async move {
                    if read_http_full(&mut stream).await.is_ok() {
                        let (code, body_text) = st.lock().expect("lock target state").clone();
                        let _ = write_http_response(&mut stream, code, "text/plain", &body_text).await;
                    }
                });
            }
        });
        Self { addr, state, task }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn set_response(&self, status: u16, body: &str) {
        let mut guard = self.state.lock().expect("lock target state");
        *guard = (status, body.to_string());
    }
}

impl Drop for FakeHttpTarget {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Loopback fake GitHub Issues API server recording issue open, comment, and close calls.
pub(crate) struct FakeGitHubServer {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    fail_close: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl FakeGitHubServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake github");
        let addr = listener.local_addr().expect("fake github addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let fail_close = Arc::new(AtomicBool::new(false));
        let next_issue = Arc::new(Mutex::new(1_u64));
        let reqs = requests.clone();
        let fail_flag = fail_close.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reqs = reqs.clone();
                let fail_flag = fail_flag.clone();
                let next_issue = next_issue.clone();
                tokio::spawn(async move {
                    let Ok(rec) = read_http_full(&mut stream).await else {
                        return;
                    };
                    let (status, resp_body) = if rec.method == "POST" && rec.path.ends_with("/issues") {
                        let mut num_guard = next_issue.lock().expect("lock issue counter");
                        let num = *num_guard;
                        *num_guard += 1;
                        (201, format!("{{\"number\":{num},\"state\":\"open\"}}"))
                    } else if rec.method == "POST" && rec.path.ends_with("/comments") {
                        (201, "{\"id\":1}".to_string())
                    } else if rec.method == "PATCH" {
                        if fail_flag.load(Ordering::Relaxed) {
                            (500, "{\"message\":\"close failed\"}".to_string())
                        } else {
                            (200, "{\"state\":\"closed\"}".to_string())
                        }
                    } else {
                        (404, "{\"message\":\"not found\"}".to_string())
                    };
                    reqs.lock().expect("lock github requests").push(rec);
                    let _ = write_http_response(&mut stream, status, "application/json", &resp_body).await;
                });
            }
        });
        Self { addr, requests, fail_close, task }
    }

    pub fn api_base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn set_fail_close(&self, fail: bool) {
        self.fail_close.store(fail, Ordering::Relaxed);
    }

    pub fn recorded(&self) -> Vec<RecordedHttpRequest> {
        self.requests.lock().expect("lock github requests").clone()
    }
}

impl Drop for FakeGitHubServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Loopback webhook receiver recording all incoming JSON POST requests.
pub(crate) struct FakeWebhookServer {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    task: JoinHandle<()>,
}

impl FakeWebhookServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake webhook");
        let addr = listener.local_addr().expect("fake webhook addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reqs = reqs.clone();
                tokio::spawn(async move {
                    if let Ok(rec) = read_http_full(&mut stream).await {
                        reqs.lock().expect("lock webhook requests").push(rec);
                        let _ = write_http_response(&mut stream, 200, "application/json", "{\"ok\":true}").await;
                    }
                });
            }
        });
        Self { addr, requests, task }
    }

    pub fn url(&self) -> String {
        format!("http://{}/hook", self.addr)
    }

    pub fn recorded(&self) -> Vec<RecordedHttpRequest> {
        self.requests.lock().expect("lock webhook requests").clone()
    }
}

impl Drop for FakeWebhookServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Recorded email delivered to the loopback fake SMTP server.
#[derive(Debug, Clone, Default)]
pub(crate) struct RecordedMail {
    pub auth_plain: Option<String>,
    pub mail_from: String,
    pub rcpt_to: Vec<String>,
    pub data: String,
}

/// Loopback fake SMTP server supporting EHLO, AUTH PLAIN, MAIL FROM, RCPT TO, DATA, QUIT.
pub(crate) struct FakeSmtpServer {
    pub addr: SocketAddr,
    mails: Arc<Mutex<Vec<RecordedMail>>>,
    task: JoinHandle<()>,
}

impl FakeSmtpServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake smtp");
        let addr = listener.local_addr().expect("fake smtp addr");
        let mails = Arc::new(Mutex::new(Vec::new()));
        let store = mails.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let store = store.clone();
                tokio::spawn(async move {
                    let _ = handle_smtp_conn(stream, store).await;
                });
            }
        });
        Self { addr, mails, task }
    }

    pub fn recorded(&self) -> Vec<RecordedMail> {
        self.mails.lock().expect("lock smtp mails").clone()
    }
}

impl Drop for FakeSmtpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_smtp_conn(stream: TcpStream, store: Arc<Mutex<Vec<RecordedMail>>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    reader.get_mut().write_all(b"220 fake.smtp.local ESMTP ready\r\n").await?;

    let mut current = RecordedMail::default();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let upper = trimmed.to_ascii_uppercase();

        if upper.starts_with("EHLO ") || upper.starts_with("HELO ") {
            reader.get_mut().write_all(b"250-fake.smtp.local\r\n250 AUTH PLAIN\r\n").await?;
        } else if let Some(rest) = trimmed.strip_prefix("AUTH PLAIN ") {
            current.auth_plain = Some(rest.to_string());
            reader.get_mut().write_all(b"235 Authentication succeeded\r\n").await?;
        } else if upper.starts_with("MAIL FROM:") {
            current.mail_from = trimmed[10..].trim().to_string();
            reader.get_mut().write_all(b"250 OK\r\n").await?;
        } else if upper.starts_with("RCPT TO:") {
            current.rcpt_to.push(trimmed[8..].trim().to_string());
            reader.get_mut().write_all(b"250 OK\r\n").await?;
        } else if upper == "DATA" {
            reader.get_mut().write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n").await?;
            let mut data = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await? == 0 {
                    break;
                }
                if line == ".\r\n" || line == ".\n" {
                    break;
                }
                data.push_str(&line);
            }
            current.data = data;
            store.lock().expect("lock smtp mails").push(current);
            current = RecordedMail::default();
            reader.get_mut().write_all(b"250 Queued\r\n").await?;
        } else if upper == "QUIT" {
            reader.get_mut().write_all(b"221 Bye\r\n").await?;
            break;
        } else {
            reader.get_mut().write_all(b"500 Unknown command\r\n").await?;
        }
    }
    Ok(())
}

async fn read_http_full(stream: &mut TcpStream) -> Result<RecordedHttpRequest, String> {
    let (req, mut body_bytes) = read_request(stream, Vec::new()).await.map_err(|e| format!("{e}"))?;
    let content_len: usize = req.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    while body_bytes.len() < content_len {
        let mut chunk = vec![0u8; content_len - body_bytes.len()];
        let n = stream.read(&mut chunk).await.map_err(|e| format!("read body: {e}"))?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
    }
    body_bytes.truncate(content_len);
    let mut headers = BTreeMap::new();
    for (k, v) in &req.headers {
        headers.insert(k.to_ascii_lowercase(), v.clone());
    }
    Ok(RecordedHttpRequest {
        method: req.method,
        path: req.target,
        headers,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    })
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        404 => "Not Found",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}
