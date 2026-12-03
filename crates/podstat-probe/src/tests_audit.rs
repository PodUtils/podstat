// SPDX-License-Identifier: 0BSD
//! Security and correctness audit tests for `podstat-probe`.

use crate::config::{
    AlertSinksConfig, GitHubIssueSinkConfig, HeartbeatTargetConfig, HttpsTargetConfig, PodsshTargetConfig,
    ProbeStateFile, SmtpSinkConfig,
};
use crate::http_probe::{HttpClient, redact_url};
use crate::runner::{StateFileLock, lock_path_for, run_probe_cycle, run_probe_cycle_with_env};
use crate::sinks::{deliver_transition_with_env, sanitize_smtp_subject, validate_github_repo};
use crate::smtp::{format_rfc5322_message, resolve_credentials, validate_config};
use crate::ssh_probe::probe_podssh_target;
use crate::test_servers::{FakeGitHubServer, FakeHttpTarget, FakeSmtpServer, TempDir, base_config};
use podstat_schema::SCHEMA_HEARTBEAT_V1;
use podstat_schema::prober::{AlertSeverity, AlertTransition, DualClockVerdict, HeartbeatV1};
use std::collections::BTreeMap;
use std::time::Duration;

#[tokio::test]
async fn prober_accepts_heartbeat_after_daemon_restart_seq_reset() {
    let dir = TempDir::new("hb-seq-reset");
    let state_path = dir.join("state.json");
    let hb_path = dir.join("node-restart.hb.json");

    let hb_before = HeartbeatV1 {
        schema: SCHEMA_HEARTBEAT_V1.to_string(),
        node: "node-restart".to_string(),
        seq: 50_000,
        sent_at_s: 1_000,
        progress: None,
        health: None,
    };
    std::fs::write(&hb_path, serde_json::to_vec(&hb_before).expect("encode hb1")).expect("write hb1");

    let mut cfg = base_config("vps-eu");
    cfg.heartbeats.push(HeartbeatTargetConfig {
        node: "node-restart".to_string(),
        source_file: Some(hb_path.clone()),
        source_url: None,
        interval_s: 60,
        interval_mult: 2,
        stall_thresholds: BTreeMap::new(),
        canary_url: None,
        canary_expect: None,
    });

    let r1 = run_probe_cycle(&cfg, &state_path, 1_000).await.expect("cycle 1");
    assert!(r1.ok);
    assert_eq!(r1.heartbeats[0].verdict, DualClockVerdict::Ok);

    // Daemon restarts and resets sequence counter to 1 at a newer timestamp.
    let hb_after = HeartbeatV1 {
        schema: SCHEMA_HEARTBEAT_V1.to_string(),
        node: "node-restart".to_string(),
        seq: 1,
        sent_at_s: 1_010,
        progress: None,
        health: None,
    };
    std::fs::write(&hb_path, serde_json::to_vec(&hb_after).expect("encode hb2")).expect("write hb2");

    let r2 = run_probe_cycle(&cfg, &state_path, 1_010).await.expect("cycle 2");
    assert!(r2.ok);
    assert_eq!(r2.heartbeats[0].verdict, DualClockVerdict::Ok);
    assert!(r2.transitions.is_empty());

    let persisted = ProbeStateFile::load(&state_path).expect("load state");
    let clock = persisted.node_clocks.get("node-restart").expect("node clock");
    assert_eq!(clock.last_heartbeat_seen_s, Some(1_010));
    assert_eq!(clock.last_heartbeat.as_ref().map(|h| h.seq), Some(1));

    // At t=1125 (125s after old heartbeat, 115s after restarted heartbeat), node stays Ok.
    let r3 = run_probe_cycle(&cfg, &state_path, 1_125).await.expect("cycle 3");
    assert!(r3.ok);
    assert_eq!(r3.heartbeats[0].verdict, DualClockVerdict::Ok);
    assert!(r3.transitions.is_empty());
}

#[tokio::test]
async fn prober_close_after_ok_two_persists_across_runs() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("close-after-ok-two");
    let state_path = dir.join("state.json");
    let target_srv = FakeHttpTarget::start(503, "down").await;

    let mut cfg = base_config("gha-us");
    cfg.open_after_failures = 1;
    cfg.close_after_ok = 2;
    cfg.https_targets.push(HttpsTargetConfig {
        name: "api".to_string(),
        url: target_srv.url("/health"),
        expected_status: 200,
        expect_substring: None,
        timeout_ms: Some(2_000),
        ca_file: None,
    });

    let http = HttpClient::direct();
    let no_env = |_: &str| None;

    let r1 = run_probe_cycle_with_env(&cfg, &state_path, 1_000, &http, &no_env).await.expect("open cycle");
    assert_eq!(r1.transitions.len(), 1);
    assert!(r1.transitions[0].opened);

    target_srv.set_response(200, "ok");
    let r2 = run_probe_cycle_with_env(&cfg, &state_path, 1_060, &http, &no_env).await.expect("ok cycle 1");
    assert!(r2.ok);
    assert!(r2.transitions.is_empty());
    let mid_state = ProbeStateFile::load(&state_path).expect("load mid state");
    assert_eq!(mid_state.alerts["probe:https:api"].consecutive_ok, 1);

    let r3 = run_probe_cycle_with_env(&cfg, &state_path, 1_120, &http, &no_env).await.expect("ok cycle 2");
    assert!(r3.ok);
    assert_eq!(r3.transitions.len(), 1);
    assert!(!r3.transitions[0].opened);
}

#[tokio::test]
async fn prober_failed_github_close_preserves_external_ref_and_records_sink_errors() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("gh-close-fail");
    let state_path = dir.join("state.json");
    let target_srv = FakeHttpTarget::start(503, "down").await;
    let gh_srv = FakeGitHubServer::start().await;

    let mut cfg = base_config("gha-us");
    cfg.open_after_failures = 1;
    cfg.close_after_ok = 1;
    cfg.https_targets.push(HttpsTargetConfig {
        name: "edge".to_string(),
        url: target_srv.url("/health"),
        expected_status: 200,
        expect_substring: None,
        timeout_ms: Some(2_000),
        ca_file: None,
    });
    cfg.sinks.github_issues.push(GitHubIssueSinkConfig {
        api_base: gh_srv.api_base(),
        repo: "PodUtils/podstat".to_string(),
        token_env: "TEST_GH_TOKEN".to_string(),
        labels: vec!["alert".to_string()],
    });

    let http = HttpClient::direct();
    let env_get = |k: &str| if k == "TEST_GH_TOKEN" { Some("secret-tok".to_string()) } else { None };

    let r1 = run_probe_cycle_with_env(&cfg, &state_path, 2_000, &http, &env_get).await.expect("open cycle");
    assert_eq!(r1.transitions.len(), 1);
    assert_eq!(r1.transitions[0].external_ref.as_deref(), Some("github:PodUtils/podstat#1"));
    assert!(r1.sink_errors.is_empty());

    // Fail the PATCH close call on recovery and confirm external_ref stays intact.
    gh_srv.set_fail_close(true);
    target_srv.set_response(200, "ok");

    let r2 = run_probe_cycle_with_env(&cfg, &state_path, 2_060, &http, &env_get).await.expect("close cycle");
    assert_eq!(r2.transitions.len(), 1);
    assert!(!r2.transitions[0].opened);
    assert!(!r2.sink_errors.is_empty());
    assert!(r2.sink_errors.iter().any(|e| e.contains("github close")));

    let state = ProbeStateFile::load(&state_path).expect("load state");
    assert_eq!(state.alerts["probe:https:edge"].external_ref.as_deref(), Some("github:PodUtils/podstat#1"));
}

#[test]
fn smtp_neutralizes_bare_cr_smuggling_before_dot_stuffing() {
    let msg = format_rfc5322_message(
        "alerts@podstat.test",
        &["ops@podstat.test".to_string()],
        "Alert",
        "line1\r.\rMAIL FROM:<evil>\r\n.line2",
    );
    assert!(msg.contains("\r\nline1\r\n..\r\nMAIL FROM:<evil>\r\n..line2\r\n.\r\n"));
    let bytes = msg.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' {
            assert_eq!(bytes.get(idx + 1).copied(), Some(b'\n'), "bare CR found at byte {idx}");
        }
    }
    assert_eq!(msg.matches("\r\n.\r\n").count(), 1);
}

#[tokio::test]
async fn smtp_sanitizes_multiline_subject_and_delivers_mail() {
    pod_testkit::need_loopback!();
    let long_raw = format!("  [OPEN] probe:https:api\r\nline2\x07\x7f{}  ", "x".repeat(240));
    let sanitized = sanitize_smtp_subject(&long_raw);
    assert!(!sanitized.bytes().any(|b| b.is_ascii_control()));
    assert!(sanitized.chars().count() <= 200);
    assert!(sanitized.starts_with("[OPEN] probe:https:api"));

    let smtp_srv = FakeSmtpServer::start().await;
    let sinks = AlertSinksConfig {
        webhooks: Vec::new(),
        github_issues: Vec::new(),
        smtp: vec![SmtpSinkConfig {
            host: smtp_srv.addr.ip().to_string(),
            port: smtp_srv.addr.port(),
            use_starttls: false,
            from: "alerts@podstat.test".to_string(),
            to: vec!["ops@podstat.test".to_string()],
            username_env: None,
            password_env: None,
        }],
    };
    let tr = AlertTransition {
        key: "probe:https:api".to_string(),
        opened: true,
        severity: AlertSeverity::Critical,
        ts_s: 5_000,
        summary: "[OPEN] probe:https:api: first line\r\nsecond line\x07".to_string(),
        detail: "first line\nsecond line".to_string(),
        external_ref: None,
    };

    let http = HttpClient::direct();
    deliver_transition_with_env(&tr, &sinks, &http, &|_| None).await.expect("smtp delivery");
    let mails = smtp_srv.recorded();
    assert_eq!(mails.len(), 1);
    assert!(mails[0].data.contains("Subject: [OPEN] probe:https:api: first line  second line\r\n"));
}

#[test]
fn smtp_rejects_angle_brackets_control_chars_and_nul_sasl() {
    let base = SmtpSinkConfig {
        host: "smtp.example.invalid".to_string(),
        port: 587,
        use_starttls: true,
        from: "alerts@example.invalid".to_string(),
        to: vec!["ops@example.invalid".to_string()],
        username_env: Some("SMTP_U".to_string()),
        password_env: Some("SMTP_P".to_string()),
    };
    assert!(validate_config(&base, "ok subject").is_ok());

    for bad_addr in [
        "<alerts@example.invalid>",
        "alerts@example.invalid>",
        "bad addr@example.invalid",
        "alerts@example.invalid\r\n",
        "alerts@example.invalid\x07",
        "alerts@example.invalid\x7f",
    ] {
        let mut bad_from = base.clone();
        bad_from.from = bad_addr.to_string();
        assert!(validate_config(&bad_from, "ok").is_err(), "expected from reject for {bad_addr:?}");

        let mut bad_to = base.clone();
        bad_to.to = vec![bad_addr.to_string()];
        assert!(validate_config(&bad_to, "ok").is_err(), "expected to reject for {bad_addr:?}");
    }

    let err_u = resolve_credentials(&base, &|k| match k {
        "SMTP_U" => Some("bad\0user".to_string()),
        "SMTP_P" => Some("goodpass".to_string()),
        _ => None,
    });
    assert!(err_u.is_err());

    let err_p = resolve_credentials(&base, &|k| match k {
        "SMTP_U" => Some("gooduser".to_string()),
        "SMTP_P" => Some("bad\0pass".to_string()),
        _ => None,
    });
    assert!(err_p.is_err());
}

#[tokio::test]
async fn github_sink_rejects_invalid_repo_and_trims_token_newlines() {
    pod_testkit::need_loopback!();
    for valid in ["PodUtils/podstat", "owner.1/repo_2-3"] {
        assert!(validate_github_repo(valid).is_ok(), "expected valid repo {valid:?}");
    }
    for bad in [
        "",
        "noslash",
        "/repo",
        "owner/",
        "../evil",
        "owner/..",
        "owner/.",
        "./repo",
        "owner/repo/extra",
        "owner/repo?x=1",
        "owner/repo#1",
        "owner/re po",
    ] {
        assert!(validate_github_repo(bad).is_err(), "expected invalid repo {bad:?}");
    }

    let gh_srv = FakeGitHubServer::start().await;
    let http = HttpClient::direct();
    let tr = AlertTransition {
        key: "probe:https:api".to_string(),
        opened: true,
        severity: AlertSeverity::Critical,
        ts_s: 6_000,
        summary: "[OPEN] probe:https:api".to_string(),
        detail: "down".to_string(),
        external_ref: None,
    };

    let bad_sinks = AlertSinksConfig {
        webhooks: Vec::new(),
        github_issues: vec![GitHubIssueSinkConfig {
            api_base: gh_srv.api_base(),
            repo: "../evil".to_string(),
            token_env: "GH_TOK".to_string(),
            labels: Vec::new(),
        }],
        smtp: Vec::new(),
    };
    let err = deliver_transition_with_env(&tr, &bad_sinks, &http, &|_| Some("tok".to_string())).await;
    assert!(err.is_err());
    assert!(gh_srv.recorded().is_empty());

    let ok_sinks = AlertSinksConfig {
        webhooks: Vec::new(),
        github_issues: vec![GitHubIssueSinkConfig {
            api_base: gh_srv.api_base(),
            repo: "PodUtils/podstat".to_string(),
            token_env: "GH_TOK".to_string(),
            labels: Vec::new(),
        }],
        smtp: Vec::new(),
    };
    let ext = deliver_transition_with_env(&tr, &ok_sinks, &http, &|_| Some("tok-123\r\n".to_string()))
        .await
        .expect("trimmed token succeeds");
    assert_eq!(ext.as_deref(), Some("github:PodUtils/podstat#1"));
    assert_eq!(gh_srv.recorded()[0].headers.get("authorization").map(String::as_str), Some("Bearer tok-123"));
}

#[tokio::test]
async fn podssh_rejects_empty_and_dash_prefixed_hosts() {
    for bad_host in ["", "   ", "-oProxyCommand=evil", " -v"] {
        let target = PodsshTargetConfig {
            name: "bad-ssh".to_string(),
            host: bad_host.to_string(),
            port: None,
            binary: Some("podstat-must-not-spawn".to_string()),
            args: Vec::new(),
            timeout_ms: Some(500),
        };
        let res = probe_podssh_target(&target, "v1", 500, 7_000).await;
        assert!(!res.ok);
        assert!(res.error.as_deref().is_some_and(|e| e.contains("invalid podssh host")));
    }
}

#[test]
fn redact_url_strips_userinfo_query_and_fragment() {
    assert_eq!(
        redact_url("https://user:pass@hooks.example.com/v1/notify?token=secret#frag"),
        "https://hooks.example.com/v1/notify"
    );
    assert_eq!(redact_url("https://u@host:8443/path/@mention?a=1"), "https://host:8443/path/@mention");
    assert_eq!(redact_url("https://api.example.com?key=secret"), "https://api.example.com");
    assert_eq!(redact_url("http://127.0.0.1:8080/health"), "http://127.0.0.1:8080/health");
}

#[tokio::test]
async fn runner_lockfile_blocks_overlap_and_cleans_stale_lock() {
    let dir = TempDir::new("state-lock");
    let state_path = dir.join("state.json");
    let lock_path = lock_path_for(&state_path);
    let cfg = base_config("v1");
    let http = HttpClient::direct();

    // Active lock blocks a second run.
    let active_lock = StateFileLock::acquire(&state_path).expect("acquire active lock");
    assert!(lock_path.exists());
    let blocked = run_probe_cycle_with_env(&cfg, &state_path, 8_000, &http, &|_| None).await;
    assert!(blocked.is_err());
    drop(active_lock);
    assert!(!lock_path.exists());

    // Normal cycle acquires and releases the lockfile.
    let report = run_probe_cycle_with_env(&cfg, &state_path, 8_060, &http, &|_| None).await.expect("unlocked run");
    assert!(report.ok);
    assert!(!lock_path.exists());

    // Stale lock older than max_age is cleaned automatically.
    std::fs::write(&lock_path, "pid=999999\n").expect("seed stale lock");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let recovered = StateFileLock::acquire_with_max_age(&state_path, Duration::from_millis(5)).expect("reclaim stale");
    assert!(lock_path.exists());
    drop(recovered);
    assert!(!lock_path.exists());
}

#[tokio::test]
async fn runner_fans_out_probes_concurrently_in_config_order() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("concurrent-order");
    let state_path = dir.join("state.json");
    let srv = FakeHttpTarget::start(200, "ok").await;

    let mut cfg = base_config("v1");
    for idx in 0..6 {
        cfg.https_targets.push(HttpsTargetConfig {
            name: format!("target-{idx:02}"),
            url: srv.url(&format!("/t/{idx}")),
            expected_status: 200,
            expect_substring: None,
            timeout_ms: Some(2_000),
            ca_file: None,
        });
    }

    let http = HttpClient::direct();
    let report = run_probe_cycle_with_env(&cfg, &state_path, 9_000, &http, &|_| None).await.expect("concurrent cycle");
    assert!(report.ok);
    let names: Vec<&str> = report.probes.iter().map(|p| p.target.as_str()).collect();
    assert_eq!(names, vec!["target-00", "target-01", "target-02", "target-03", "target-04", "target-05"]);
}
