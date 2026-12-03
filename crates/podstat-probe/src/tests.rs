// SPDX-License-Identifier: 0BSD
//! Offline loopback integration tests for prober hysteresis, heartbeats, and vantages.

use crate::config::{
    GitHubIssueSinkConfig, HeartbeatTargetConfig, HttpsTargetConfig, PeerVantageConfig, ProbeStateFile,
    WebhookSinkConfig,
};
use crate::http_probe::HttpClient;
use crate::runner::{run_probe_cycle, run_probe_cycle_with_env};
use crate::test_servers::{FakeGitHubServer, FakeHttpTarget, FakeWebhookServer, TempDir, base_config};
use podstat_schema::prober::{DualClockVerdict, HeartbeatV1, TargetProbeResult};
use podstat_schema::{SCHEMA_HEARTBEAT_V1, SCHEMA_PROBE_V1};
use std::collections::BTreeMap;

#[tokio::test]
async fn prober_three_failures_open_one_github_issue_and_close_on_recovery() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("gh-hysteresis");
    let state_path = dir.join("state.json");

    let target_srv = FakeHttpTarget::start(503, "down").await;
    let gh_srv = FakeGitHubServer::start().await;
    let hook_srv = FakeWebhookServer::start().await;

    let mut cfg = base_config("gha-us-east");
    cfg.https_targets.push(HttpsTargetConfig {
        name: "api-edge".to_string(),
        url: target_srv.url("/health"),
        expected_status: 200,
        expect_substring: Some("healthy".to_string()),
        timeout_ms: Some(2_000),
        ca_file: None,
    });
    cfg.sinks.github_issues.push(GitHubIssueSinkConfig {
        api_base: gh_srv.api_base(),
        repo: "PodUtils/podstat".to_string(),
        token_env: "PODSTAT_TEST_GH_TOKEN".to_string(),
        labels: vec!["alert".to_string()],
    });
    let mut hook_headers = BTreeMap::new();
    hook_headers.insert("X-Probe-Source".to_string(), "podstat-test".to_string());
    cfg.sinks.webhooks.push(WebhookSinkConfig { url: hook_srv.url(), headers: hook_headers });

    let http = HttpClient::direct();
    let env_get = |k: &str| {
        if k == "PODSTAT_TEST_GH_TOKEN" { Some("test-secret-token".to_string()) } else { None }
    };

    // Failures 1 and 2 stay below threshold (3): zero transitions, zero issues.
    let r1 = run_probe_cycle_with_env(&cfg, &state_path, 1_000, &http, &env_get).await.expect("cycle 1");
    assert_eq!(r1.schema, SCHEMA_PROBE_V1);
    assert!(!r1.ok);
    assert!(r1.transitions.is_empty());
    assert!(gh_srv.recorded().is_empty());

    let r2 = run_probe_cycle_with_env(&cfg, &state_path, 1_060, &http, &env_get).await.expect("cycle 2");
    assert!(r2.transitions.is_empty());
    assert!(gh_srv.recorded().is_empty());

    // Failure 3 opens one GitHub issue and delivers one webhook.
    let r3 = run_probe_cycle_with_env(&cfg, &state_path, 1_120, &http, &env_get).await.expect("cycle 3");
    assert_eq!(r3.transitions.len(), 1);
    assert!(r3.transitions[0].opened);
    assert_eq!(r3.transitions[0].external_ref.as_deref(), Some("github:PodUtils/podstat#1"));
    assert_eq!(gh_srv.recorded().len(), 1);
    assert_eq!(gh_srv.recorded()[0].method, "POST");
    assert_eq!(gh_srv.recorded()[0].path, "/repos/PodUtils/podstat/issues");
    assert_eq!(gh_srv.recorded()[0].headers.get("authorization").map(String::as_str), Some("Bearer test-secret-token"));
    assert_eq!(hook_srv.recorded().len(), 1);
    assert_eq!(hook_srv.recorded()[0].headers.get("x-probe-source").map(String::as_str), Some("podstat-test"));

    // Failure 4 does not open a duplicate issue or duplicate webhook.
    let r4 = run_probe_cycle_with_env(&cfg, &state_path, 1_180, &http, &env_get).await.expect("cycle 4");
    assert!(r4.transitions.is_empty());
    assert_eq!(gh_srv.recorded().len(), 1);
    assert_eq!(hook_srv.recorded().len(), 1);

    // Recovery posts a comment, closes issue #1, and delivers the resolved webhook.
    target_srv.set_response(200, "all systems healthy");
    let r5 = run_probe_cycle_with_env(&cfg, &state_path, 1_240, &http, &env_get).await.expect("cycle 5");
    assert!(r5.ok);
    assert_eq!(r5.transitions.len(), 1);
    assert!(!r5.transitions[0].opened);
    assert_eq!(r5.transitions[0].external_ref.as_deref(), Some("github:PodUtils/podstat#1"));

    let gh_calls = gh_srv.recorded();
    assert_eq!(gh_calls.len(), 3);
    assert_eq!(gh_calls[1].method, "POST");
    assert_eq!(gh_calls[1].path, "/repos/PodUtils/podstat/issues/1/comments");
    assert_eq!(gh_calls[2].method, "PATCH");
    assert_eq!(gh_calls[2].path, "/repos/PodUtils/podstat/issues/1");
    assert!(gh_calls[2].body.contains("\"closed\""));
    assert_eq!(hook_srv.recorded().len(), 2);

    // Steady OK produces no more transitions or GitHub requests.
    let r6 = run_probe_cycle_with_env(&cfg, &state_path, 1_300, &http, &env_get).await.expect("cycle 6");
    assert!(r6.transitions.is_empty());
    assert_eq!(gh_srv.recorded().len(), 3);
}

#[tokio::test]
async fn prober_missed_heartbeat_fires_within_two_periods_and_never_pinged_alerts() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("heartbeats");
    let state_path = dir.join("state.json");
    let hb_alpha_path = dir.join("node-alpha.hb.json");
    let hb_never_path = dir.join("node-never.hb.json");

    let canary_srv = FakeHttpTarget::start(200, "canary-marker-ok").await;

    let mut progress = BTreeMap::new();
    progress.insert("logs_oldest_unacked_s".to_string(), 10);
    let hb = HeartbeatV1 {
        schema: SCHEMA_HEARTBEAT_V1.to_string(),
        node: "node-alpha".to_string(),
        seq: 1,
        sent_at_s: 1_000,
        progress: Some(progress),
        health: None,
    };
    std::fs::write(&hb_alpha_path, serde_json::to_vec(&hb).expect("json hb")).expect("write hb file");

    let mut stall_thresholds = BTreeMap::new();
    stall_thresholds.insert("logs_oldest_unacked_s".to_string(), 120);

    let mut cfg = base_config("vps-eu");
    cfg.heartbeats.push(HeartbeatTargetConfig {
        node: "node-alpha".to_string(),
        source_file: Some(hb_alpha_path.clone()),
        source_url: None,
        interval_s: 60,
        interval_mult: 2,
        stall_thresholds,
        canary_url: Some(canary_srv.url("/canary")),
        canary_expect: Some("canary-marker-ok".to_string()),
    });
    cfg.heartbeats.push(HeartbeatTargetConfig {
        node: "node-never".to_string(),
        source_file: Some(hb_never_path),
        source_url: None,
        interval_s: 60,
        interval_mult: 2,
        stall_thresholds: BTreeMap::new(),
        canary_url: None,
        canary_expect: None,
    });

    // Cycle 1 at t=1000: alpha is fresh, never-pinged is within its initial 2-period window.
    let r1 = run_probe_cycle(&cfg, &state_path, 1_000).await.expect("hb cycle 1");
    assert!(r1.ok);
    assert_eq!(r1.heartbeats[0].verdict, DualClockVerdict::Ok);
    assert_eq!(r1.heartbeats[0].canary_ok, Some(true));
    assert_eq!(r1.heartbeats[1].verdict, DualClockVerdict::Ok);

    // Cycle 2 at t=1060 (1 period): still within 2-period window (120s).
    let r2 = run_probe_cycle(&cfg, &state_path, 1_060).await.expect("hb cycle 2");
    assert!(r2.ok);
    assert_eq!(r2.heartbeats[0].verdict, DualClockVerdict::Ok);
    assert_eq!(r2.heartbeats[1].verdict, DualClockVerdict::Ok);

    // Cycle 3 at t=1121 (past 2 periods = 120s): both missed heartbeat and never-pinged alert.
    let r3 = run_probe_cycle(&cfg, &state_path, 1_121).await.expect("hb cycle 3");
    assert!(!r3.ok);
    assert_eq!(r3.heartbeats[0].verdict, DualClockVerdict::Silent { silent_s: 121, dead_after_s: 120 });
    assert_eq!(r3.heartbeats[1].verdict, DualClockVerdict::Silent { silent_s: 121, dead_after_s: 120 });
    assert_eq!(r3.transitions.len(), 2);
    assert!(r3.transitions.iter().all(|tr| tr.opened));

    // A fresh heartbeat with stalled progress triggers Stalled rather than Ok.
    let mut stalled_progress = BTreeMap::new();
    stalled_progress.insert("logs_oldest_unacked_s".to_string(), 200);
    let hb2 = HeartbeatV1 {
        schema: SCHEMA_HEARTBEAT_V1.to_string(),
        node: "node-alpha".to_string(),
        seq: 2,
        sent_at_s: 1_180,
        progress: Some(stalled_progress),
        health: None,
    };
    std::fs::write(&hb_alpha_path, serde_json::to_vec(&hb2).expect("json hb2")).expect("write hb2");

    let r4 = run_probe_cycle(&cfg, &state_path, 1_180).await.expect("hb cycle 4");
    assert_eq!(
        r4.heartbeats[0].verdict,
        DualClockVerdict::Stalled { key: "logs_oldest_unacked_s".to_string(), age_s: 200, threshold_s: 120 }
    );
}

#[tokio::test]
async fn prober_two_vantages_disagree_reports_disagreement() {
    pod_testkit::need_loopback!();
    let dir = TempDir::new("vantage-disagree");
    let local_state = dir.join("us-east.state.json");
    let peer_state = dir.join("tokyo.state.json");

    let target_srv = FakeHttpTarget::start(200, "ok").await;

    let mut peer = ProbeStateFile::new("vps-tokyo");
    peer.last_run_s = 2_000;
    peer.last_probes.push(TargetProbeResult {
        target: "web-front".to_string(),
        kind: "https".to_string(),
        vantage: "vps-tokyo".to_string(),
        ok: false,
        rtt_ms: 420,
        status_code: None,
        error: Some("connect timeout".to_string()),
        ts_s: 2_000,
    });
    peer.save_atomic(&peer_state).expect("save peer state");

    let mut cfg = base_config("gha-us-east");
    cfg.https_targets.push(HttpsTargetConfig {
        name: "web-front".to_string(),
        url: target_srv.url("/"),
        expected_status: 200,
        expect_substring: None,
        timeout_ms: Some(2_000),
        ca_file: None,
    });
    cfg.peer_vantages.push(PeerVantageConfig {
        name: "vps-tokyo".to_string(),
        state_file: Some(peer_state.clone()),
        url: None,
    });

    let report = run_probe_cycle(&cfg, &local_state, 2_000).await.expect("disagreement cycle");
    assert!(!report.ok);
    assert_eq!(report.disagreements.len(), 1);
    assert_eq!(report.disagreements[0].target, "web-front");
    assert_eq!(report.disagreements[0].ok_vantages, vec!["gha-us-east"]);
    assert_eq!(report.disagreements[0].failed_vantages, vec!["vps-tokyo"]);

    // Once the peer also observes OK, disagreement clears.
    peer.last_probes[0].ok = true;
    peer.last_probes[0].error = None;
    peer.last_probes[0].ts_s = 2_060;
    peer.save_atomic(&peer_state).expect("update peer state");

    let report2 = run_probe_cycle(&cfg, &local_state, 2_060).await.expect("agreement cycle");
    assert!(report2.ok);
    assert!(report2.disagreements.is_empty());
}
