// SPDX-License-Identifier: 0BSD
//! Outbound alert sinks: webhook, GitHub Issues open/close, and SMTP email.

use crate::config::{AlertSinksConfig, GitHubIssueSinkConfig, WebhookSinkConfig};
use crate::http_probe::{HttpClient, redact_url};
use crate::smtp::send_smtp_mail_with_env;
use podstat_schema::prober::AlertTransition;
use serde_json::json;
use std::time::Duration;

const SINK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SMTP_SUBJECT_CHARS: usize = 200;

/// Outcome of delivering one alert transition across all configured sinks.
pub(crate) struct DeliveryOutcome {
    pub external_ref: Option<String>,
    pub github_close_ok: bool,
    pub errors: Vec<String>,
}

/// Delivers one alert transition to all configured sinks.
///
/// Returns `Ok(Some(external_ref))` when a GitHub issue is created on open.
pub async fn deliver_transition(
    transition: &AlertTransition,
    sinks: &AlertSinksConfig,
    http: &HttpClient,
) -> Result<Option<String>, Vec<String>> {
    deliver_transition_with_env(transition, sinks, http, &|k| std::env::var(k).ok()).await
}

/// Delivers one alert transition using a caller-supplied environment lookup.
pub async fn deliver_transition_with_env<F>(
    transition: &AlertTransition,
    sinks: &AlertSinksConfig,
    http: &HttpClient,
    env_get: &F,
) -> Result<Option<String>, Vec<String>>
where
    F: Fn(&str) -> Option<String>,
{
    let outcome = deliver_transition_detailed(transition, sinks, http, env_get).await;
    if outcome.errors.is_empty() { Ok(outcome.external_ref) } else { Err(outcome.errors) }
}

/// Delivers to all sinks, preserving any returned `external_ref` even if another sink fails.
pub(crate) async fn deliver_transition_detailed<F>(
    transition: &AlertTransition,
    sinks: &AlertSinksConfig,
    http: &HttpClient,
    env_get: &F,
) -> DeliveryOutcome
where
    F: Fn(&str) -> Option<String>,
{
    let mut external_ref: Option<String> = None;
    let mut github_close_ok = true;
    let mut errors: Vec<String> = Vec::new();

    for webhook in &sinks.webhooks {
        if let Err(err) = deliver_webhook(transition, webhook, http).await {
            errors.push(err);
        }
    }

    for gh in &sinks.github_issues {
        match deliver_github_issue(transition, gh, http, env_get).await {
            Ok(Some(ext)) => {
                if external_ref.is_none() {
                    external_ref = Some(ext);
                }
            }
            Ok(None) => {}
            Err(err) => {
                if !transition.opened {
                    github_close_ok = false;
                }
                errors.push(err);
            }
        }
    }

    let mail_subject = sanitize_smtp_subject(&transition.summary);
    let mail_body = format_email_body(transition);
    for smtp_cfg in &sinks.smtp {
        if let Err(err) =
            send_smtp_mail_with_env(smtp_cfg, &mail_subject, &mail_body, http.tls_context(), SINK_TIMEOUT, env_get)
                .await
        {
            errors.push(err);
        }
    }

    DeliveryOutcome { external_ref, github_close_ok, errors }
}

async fn deliver_webhook(
    transition: &AlertTransition,
    cfg: &WebhookSinkConfig,
    http: &HttpClient,
) -> Result<(), String> {
    let safe_url = redact_url(&cfg.url);
    let payload = serde_json::to_value(transition).map_err(|e| format!("webhook serialize failed: {e}"))?;
    let headers: Vec<(String, String)> = cfg.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let (status, _) = http
        .send_json("POST", &cfg.url, &headers, &payload, SINK_TIMEOUT)
        .await
        .map_err(|e| format!("webhook {safe_url}: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(format!("webhook {safe_url}: HTTP {status}"));
    }
    Ok(())
}

async fn deliver_github_issue<F>(
    transition: &AlertTransition,
    cfg: &GitHubIssueSinkConfig,
    http: &HttpClient,
    env_get: &F,
) -> Result<Option<String>, String>
where
    F: Fn(&str) -> Option<String>,
{
    validate_github_repo(&cfg.repo)?;

    let close_number = if !transition.opened {
        let Some(ext_ref) = transition.external_ref.as_deref() else {
            return Ok(None);
        };
        let Some(number) = parse_github_ref(ext_ref, &cfg.repo) else {
            return Ok(None);
        };
        Some(number)
    } else {
        None
    };

    let token = env_get(&cfg.token_env)
        .map(|v| v.trim_matches(['\r', '\n']).to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("github sink {}: env var {} is not set", cfg.repo, cfg.token_env))?;
    if token.bytes().any(|b| b.is_ascii_control()) {
        return Err(format!("github sink {}: env var {} contains control characters", cfg.repo, cfg.token_env));
    }

    let base = cfg.api_base.trim_end_matches('/');
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Accept".to_string(), "application/vnd.github+json".to_string()),
        ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
    ];

    if transition.opened {
        let url = format!("{base}/repos/{}/issues", cfg.repo);
        let payload = json!({
            "title": transition.summary,
            "body": format_github_open_body(transition),
            "labels": cfg.labels,
        });
        let (status, body) = http
            .send_json("POST", &url, &headers, &payload, SINK_TIMEOUT)
            .await
            .map_err(|e| format!("github open {}: {e}", cfg.repo))?;
        if !(200..300).contains(&status) {
            return Err(format!("github open {}: HTTP {status}", cfg.repo));
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("github open {} parse response: {e}", cfg.repo))?;
        let number = parsed
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| format!("github open {}: missing issue number", cfg.repo))?;
        return Ok(Some(format!("github:{}#{number}", cfg.repo)));
    }

    let Some(number) = close_number else {
        return Ok(None);
    };

    let comment_url = format!("{base}/repos/{}/issues/{number}/comments", cfg.repo);
    let comment_payload = json!({
        "body": format_github_close_body(transition),
    });
    let (comment_status, _) = http
        .send_json("POST", &comment_url, &headers, &comment_payload, SINK_TIMEOUT)
        .await
        .map_err(|e| format!("github comment {}#{number}: {e}", cfg.repo))?;
    if !(200..300).contains(&comment_status) {
        return Err(format!("github comment {}#{number}: HTTP {comment_status}", cfg.repo));
    }

    let close_url = format!("{base}/repos/{}/issues/{number}", cfg.repo);
    let close_payload = json!({ "state": "closed" });
    let (close_status, _) = http
        .send_json("PATCH", &close_url, &headers, &close_payload, SINK_TIMEOUT)
        .await
        .map_err(|e| format!("github close {}#{number}: {e}", cfg.repo))?;
    if !(200..300).contains(&close_status) {
        return Err(format!("github close {}#{number}: HTTP {close_status}", cfg.repo));
    }

    Ok(None)
}

/// Validates that `repo` matches `owner/name` with safe ASCII path segments.
pub(crate) fn validate_github_repo(repo: &str) -> Result<(), String> {
    let mut parts = repo.split('/');
    let Some(owner) = parts.next() else {
        return Err(format!("github sink invalid repo {repo:?}: expected owner/name"));
    };
    let Some(name) = parts.next() else {
        return Err(format!("github sink invalid repo {repo:?}: expected owner/name"));
    };
    if parts.next().is_some() || !is_valid_repo_segment(owner) || !is_valid_repo_segment(name) {
        return Err(format!("github sink invalid repo {repo:?}: expected owner/name"));
    }
    Ok(())
}

fn is_valid_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Replaces line breaks and ASCII control characters in an email subject and caps length.
pub(crate) fn sanitize_smtp_subject(raw: &str) -> String {
    let cleaned: String = raw.chars().map(|c| if c.is_ascii_control() { ' ' } else { c }).collect();
    cleaned.trim().chars().take(MAX_SMTP_SUBJECT_CHARS).collect::<String>().trim_end().to_string()
}

/// Parses `"github:owner/repo#N"` and returns `Some(N)` when the repository matches `repo`.
pub(crate) fn parse_github_ref(ext_ref: &str, repo: &str) -> Option<u64> {
    let rest = ext_ref.strip_prefix("github:")?;
    let (ref_repo, num_str) = rest.rsplit_once('#')?;
    if ref_repo != repo {
        return None;
    }
    num_str.parse::<u64>().ok()
}

fn format_github_open_body(tr: &AlertTransition) -> String {
    format!(
        "Alert opened.\n\n- Key: `{}`\n- Severity: `{:?}`\n- Timestamp: `{}`\n- Detail: {}\n",
        tr.key, tr.severity, tr.ts_s, tr.detail
    )
}

fn format_github_close_body(tr: &AlertTransition) -> String {
    format!("Alert resolved.\n\n- Key: `{}`\n- Timestamp: `{}`\n- Detail: {}\n", tr.key, tr.ts_s, tr.detail)
}

fn format_email_body(tr: &AlertTransition) -> String {
    let state = if tr.opened { "OPEN" } else { "RESOLVED" };
    format!(
        "State: {state}\nKey: {}\nSeverity: {:?}\nTimestamp: {}\nDetail: {}\n",
        tr.key, tr.severity, tr.ts_s, tr.detail
    )
}
