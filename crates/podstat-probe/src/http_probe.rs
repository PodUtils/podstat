// SPDX-License-Identifier: 0BSD
//! Async HTTP and HTTPS probe client built on `pod-tls`, `pod-dns`, and `pod-proxy`.

use crate::config::HttpsTargetConfig;
use pod_dns::Resolver;
use pod_proxy::client::Request;
use pod_proxy::http::Response;
use pod_proxy::{Client, Dialer, Environment, ProxyChoice, Settings as ProxySettings};
use pod_tls::{Context as TlsContext, Settings as TlsSettings, Trust, Words};
use podstat_schema::prober::TargetProbeResult;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const USER_AGENT: &str = "podstat-probe/0.1";
const MAX_PROBE_BODY: usize = 2 * 1024 * 1024;

/// Shared HTTP/HTTPS client backed by `pod-tls`, `pod-dns`, and `pod-proxy`.
#[derive(Clone)]
pub struct HttpClient {
    tls_context: Arc<TlsContext>,
    dialer: Arc<Dialer>,
    client: Client,
}

impl HttpClient {
    /// Creates an HTTP client that honors environment proxies and bypasses loopback.
    pub fn new() -> Self {
        let env = Environment::read(&|name| std::env::var_os(name));
        Self::with_proxy_choice(ProxyChoice::FromEnvironment(env))
    }

    /// Creates an HTTP client that always dials directly without a proxy.
    pub fn direct() -> Self {
        Self::with_proxy_choice(ProxyChoice::Direct)
    }

    fn with_proxy_choice(choice: ProxyChoice) -> Self {
        let provider = Arc::new(pod_tls::crypto::provider());
        let tls_settings = TlsSettings::new(Words::new("podstat"));
        let tls_context = Arc::new(TlsContext::new(provider, tls_settings));
        let resolver = Arc::new(Resolver::new(pod_dns::Settings::default()));
        let proxy_settings = ProxySettings::new("podstat", choice);
        let dialer =
            Arc::new(Dialer::new(proxy_settings, resolver).with_proxy_tls(tls_context.clone(), Trust::Default));
        let client =
            Client::new(tls_context.clone(), dialer.clone()).with_keep_alive(false).with_user_agent(USER_AGENT);
        Self { tls_context, dialer, client }
    }

    /// Returns the shared TLS context for reuse by STARTTLS sinks.
    pub fn tls_context(&self) -> &Arc<TlsContext> {
        &self.tls_context
    }

    /// Returns the shared proxy-aware dialer.
    pub fn dialer(&self) -> &Arc<Dialer> {
        &self.dialer
    }

    /// Sends one HTTP or HTTPS request with a strict timeout and optional CA bundle.
    pub async fn send_request(
        &self,
        method: &'static str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        timeout: Duration,
        ca_file: Option<&Path>,
    ) -> Result<Response, String> {
        let mut req = Request::new(method, url).timeout(timeout).max_body(MAX_PROBE_BODY);
        for (name, value) in headers {
            req = req.header(name, value.clone());
        }
        if let Some(bytes) = body {
            req = req.body(bytes);
        }
        if let Some(path) = ca_file {
            req = req.trust(Trust::File(path.to_path_buf()));
        }

        let work = self.client.send(req);
        match tokio::time::timeout(timeout, work).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(failure)) => {
                let raw = failure.chain();
                let safe = redact_url(url);
                Err(if safe == url { raw } else { raw.replace(url, &safe) })
            }
            Err(_) => Err(format!("{method} {}: timed out after {} ms", redact_url(url), timeout.as_millis())),
        }
    }

    /// Performs a GET request and returns `(status_code, body_text)`.
    pub async fn get_text(
        &self,
        url: &str,
        timeout: Duration,
        ca_file: Option<&Path>,
    ) -> Result<(u16, String), String> {
        let resp = self.send_request("GET", url, &[], None, timeout, ca_file).await?;
        Ok((resp.status, resp.text()))
    }

    /// Sends a JSON request (`POST`, `PATCH`, or `PUT`) and returns `(status_code, body_text)`.
    pub async fn send_json(
        &self,
        method: &'static str,
        url: &str,
        extra_headers: &[(String, String)],
        payload: &serde_json::Value,
        timeout: Duration,
    ) -> Result<(u16, String), String> {
        let encoded = serde_json::to_vec(payload).map_err(|e| format!("encode JSON payload failed: {e}"))?;
        let mut headers = Vec::with_capacity(extra_headers.len() + 1);
        let has_content_type = extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        if !has_content_type {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
        }
        headers.extend(extra_headers.iter().cloned());

        let resp = self.send_request(method, url, &headers, Some(encoded), timeout, None).await?;
        Ok((resp.status, resp.text()))
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Probes one HTTP or HTTPS target and returns a `TargetProbeResult`.
pub async fn probe_https_target(
    client: &HttpClient,
    target: &HttpsTargetConfig,
    vantage: &str,
    default_timeout_ms: u64,
    now_s: i64,
) -> TargetProbeResult {
    let timeout_ms = target.timeout_ms.unwrap_or(default_timeout_ms).max(1);
    let timeout = Duration::from_millis(timeout_ms);
    let started = Instant::now();

    let result = client.get_text(&target.url, timeout, target.ca_file.as_deref()).await;
    let rtt_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    match result {
        Err(err) => TargetProbeResult {
            target: target.name.clone(),
            kind: "https".to_string(),
            vantage: vantage.to_string(),
            ok: false,
            rtt_ms,
            status_code: None,
            error: Some(err),
            ts_s: now_s,
        },
        Ok((status, body)) => {
            let error = validate_response(status, &body, target);
            TargetProbeResult {
                target: target.name.clone(),
                kind: "https".to_string(),
                vantage: vantage.to_string(),
                ok: error.is_none(),
                rtt_ms,
                status_code: Some(status),
                error,
                ts_s: now_s,
            }
        }
    }
}

/// Strips `userinfo@`, `?query`, and `#fragment` from a URL for safe error messages.
pub fn redact_url(url: &str) -> String {
    let without_qf = match url.find(['?', '#']) {
        Some(idx) => &url[..idx],
        None => url,
    };
    let Some(scheme_end) = without_qf.find("://") else {
        return without_qf.to_string();
    };
    let prefix = &without_qf[..scheme_end + 3];
    let rest = &without_qf[scheme_end + 3..];
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, ""),
    };
    let clean_authority = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    format!("{prefix}{clean_authority}{path}")
}

fn validate_response(status: u16, body: &str, target: &HttpsTargetConfig) -> Option<String> {
    if status != target.expected_status {
        return Some(format!("HTTP status {status} did not match expected {}", target.expected_status));
    }
    if let Some(needle) = &target.expect_substring
        && !body.contains(needle.as_str())
    {
        return Some(format!("response body did not contain {needle:?}"));
    }
    None
}
