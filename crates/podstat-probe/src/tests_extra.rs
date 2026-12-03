// SPDX-License-Identifier: 0BSD
//! Offline loopback tests for SMTP sink delivery, `podssh` probes, and config defaults.

use crate::config::{HttpsTargetConfig, PodsshTargetConfig, ProbeConfig, SmtpSinkConfig};
use crate::http_probe::HttpClient;
use crate::runner::run_probe_cycle_with_env;
use crate::sinks::parse_github_ref;
use crate::smtp::{encode_base64, format_rfc5322_message};
use crate::ssh_probe::probe_podssh_target;
use crate::test_servers::{FakeHttpTarget, FakeSmtpServer, TempDir, base_config};

#[tokio::test]
async fn prober_smtp_sink_delivers_open_and_recovery_mail() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("smtp-sink");
    let state_path = dir.join("state.json");

    let target_srv = FakeHttpTarget::start(503, "down").await;
    let smtp_srv = FakeSmtpServer::start().await;

    let mut cfg = base_config("gha-us-west");
    cfg.open_after_failures = 1;
    cfg.https_targets.push(HttpsTargetConfig {
        name: "origin".to_string(),
        url: target_srv.url("/status"),
        expected_status: 200,
        expect_substring: None,
        timeout_ms: Some(2_000),
        ca_file: None,
    });
    cfg.sinks.smtp.push(SmtpSinkConfig {
        host: smtp_srv.addr.ip().to_string(),
        port: smtp_srv.addr.port(),
        use_starttls: false,
        from: "alerts@podstat.test".to_string(),
        to: vec!["ops@podstat.test".to_string()],
        username_env: Some("SMTP_TEST_USER".to_string()),
        password_env: Some("SMTP_TEST_PASS".to_string()),
    });

    let http = HttpClient::direct();
    let env_get = |k: &str| match k {
        "SMTP_TEST_USER" => Some("mailer".to_string()),
        "SMTP_TEST_PASS" => Some("secret-pass".to_string()),
        _ => None,
    };

    let r1 = run_probe_cycle_with_env(&cfg, &state_path, 3_000, &http, &env_get).await.expect("smtp open cycle");
    assert_eq!(r1.transitions.len(), 1);
    assert!(r1.transitions[0].opened);

    target_srv.set_response(200, "ok");
    let r2 = run_probe_cycle_with_env(&cfg, &state_path, 3_060, &http, &env_get).await.expect("smtp close cycle");
    assert_eq!(r2.transitions.len(), 1);
    assert!(!r2.transitions[0].opened);

    let mails = smtp_srv.recorded();
    assert_eq!(mails.len(), 2);
    assert_eq!(mails[0].mail_from, "<alerts@podstat.test>");
    assert_eq!(mails[0].rcpt_to, vec!["<ops@podstat.test>"]);
    assert_eq!(mails[0].auth_plain.as_deref(), Some(encode_base64(b"\0mailer\0secret-pass").as_str()));
    assert!(mails[0].data.contains("[OPEN] probe:https:origin"));
    assert!(mails[1].data.contains("[RESOLVED] probe:https:origin"));
}

#[tokio::test]
async fn prober_podssh_target_timeout_and_success() {
    #[cfg(unix)]
    let (ok_bin, ok_args, fail_args, slow_args) = (
        "/bin/sh".to_string(),
        vec!["-c".to_string(), "exit 0".to_string()],
        vec!["-c".to_string(), "echo permission denied >&2; exit 255".to_string()],
        vec!["-c".to_string(), "sleep 5".to_string()],
    );
    #[cfg(windows)]
    let (ok_bin, ok_args, fail_args, slow_args) = (
        "cmd".to_string(),
        vec!["/C".to_string(), "exit 0".to_string()],
        vec!["/C".to_string(), "echo permission denied 1>&2 & exit /B 255".to_string()],
        vec!["/C".to_string(), "ping -n 6 127.0.0.1 >NUL".to_string()],
    );

    let ok_target = PodsshTargetConfig {
        name: "node-ok".to_string(),
        host: "node-ok.internal".to_string(),
        port: None,
        binary: Some(ok_bin.clone()),
        args: ok_args,
        timeout_ms: Some(2_000),
    };
    let ok_res = probe_podssh_target(&ok_target, "v1", 2_000, 4_000).await;
    assert!(ok_res.ok, "unexpected err: {:?}", ok_res.error);
    assert_eq!(ok_res.kind, "podssh");

    let fail_target = PodsshTargetConfig {
        name: "node-fail".to_string(),
        host: "node-fail.internal".to_string(),
        port: None,
        binary: Some(ok_bin.clone()),
        args: fail_args,
        timeout_ms: Some(2_000),
    };
    let fail_res = probe_podssh_target(&fail_target, "v1", 2_000, 4_001).await;
    assert!(!fail_res.ok);
    assert!(fail_res.error.as_deref().is_some_and(|e| e.contains("255") && e.contains("permission denied")));

    let slow_target = PodsshTargetConfig {
        name: "node-slow".to_string(),
        host: "node-slow.internal".to_string(),
        port: None,
        binary: Some(ok_bin),
        args: slow_args,
        timeout_ms: Some(150),
    };
    let slow_res = probe_podssh_target(&slow_target, "v1", 2_000, 4_002).await;
    assert!(!slow_res.ok);
    assert!(slow_res.error.as_deref().is_some_and(|e| e.contains("timed out")));

    let missing_target = PodsshTargetConfig {
        name: "node-missing".to_string(),
        host: "node-missing.internal".to_string(),
        port: None,
        binary: Some("podstat-definitely-missing-binary-xyz".to_string()),
        args: Vec::new(),
        timeout_ms: Some(500),
    };
    let missing_res = probe_podssh_target(&missing_target, "v1", 2_000, 4_003).await;
    assert!(!missing_res.ok);
    assert!(missing_res.error.as_deref().is_some_and(|e| e.contains("spawn")));
}

#[test]
fn config_toml_defaults_and_helpers() {
    let raw = r#"
vantage = "vps-tokyo"

[[https_targets]]
name = "api"
url = "https://example.invalid/health"

[[podssh_targets]]
name = "edge"
host = "edge.internal"

[[heartbeats]]
node = "node-1"

[[sinks.github_issues]]
repo = "PodUtils/podstat"
token_env = "GH_TOKEN"

[[sinks.smtp]]
host = "smtp.example.invalid"
from = "a@example.invalid"
to = ["b@example.invalid"]
"#;
    let cfg = ProbeConfig::from_toml_str(raw).expect("parse toml");
    assert_eq!(cfg.vantage, "vps-tokyo");
    assert_eq!(cfg.open_after_failures, 3);
    assert_eq!(cfg.close_after_ok, 1);
    assert_eq!(cfg.timeout_ms, 10_000);
    assert_eq!(cfg.https_targets[0].expected_status, 200);
    assert_eq!(cfg.podssh_targets[0].effective_binary(), "podssh");
    assert_eq!(cfg.heartbeats[0].interval_s, 60);
    assert_eq!(cfg.heartbeats[0].interval_mult, 2);
    assert_eq!(cfg.sinks.github_issues[0].api_base, "https://api.github.com");
    assert_eq!(cfg.sinks.smtp[0].port, 587);
    assert!(cfg.sinks.smtp[0].use_starttls);

    assert_eq!(parse_github_ref("github:PodUtils/podstat#42", "PodUtils/podstat"), Some(42));
    assert_eq!(parse_github_ref("github:Other/repo#42", "PodUtils/podstat"), None);

    assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
    let msg = format_rfc5322_message("a@test", &["b@test".to_string()], "Subj", ".dot-line\nnormal");
    assert!(msg.contains("\r\n..dot-line\r\nnormal\r\n.\r\n"));
}
