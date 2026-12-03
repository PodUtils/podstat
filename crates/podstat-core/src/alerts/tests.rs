// SPDX-License-Identifier: 0BSD
//! Tests for stateful alert hysteresis, host thresholds, and vantage disagreements.

use super::*;
use podstat_schema::SCHEMA_SNAPSHOT_V1;
use podstat_schema::bench::CanarySummary;
use podstat_schema::telemetry::{
    CpuSample, HealthSummary, KmsgEvent, KmsgKind, MountSample, PsiMetric, PsiSample, TelemetryFrame,
};

fn empty_frame() -> TelemetryFrame {
    TelemetryFrame {
        schema: SCHEMA_SNAPSHOT_V1.to_string(),
        node_id: "node-1".to_string(),
        seq: 1,
        ts_ms: 1_000_000,
        uptime_s: 3_600.0,
        collectors: BTreeMap::new(),
        net: Vec::new(),
        cpu: None,
        psi: None,
        disks: Vec::new(),
        mounts: Vec::new(),
        mem: None,
        canary: None,
        health: HealthSummary::default(),
        ext: BTreeMap::new(),
    }
}

#[test]
fn alert_engine_open_once_and_close_on_recovery() {
    let mut engine = AlertEngine::new();
    let policy = AlertPolicy::default();

    assert!(engine.record("https:api", false, AlertSeverity::Critical, "timeout 1", 10, &policy).is_none());
    assert!(engine.record("https:api", false, AlertSeverity::Critical, "timeout 2", 20, &policy).is_none());

    let open = engine
        .record("https:api", false, AlertSeverity::Critical, "timeout 3", 30, &policy)
        .expect("must open on 3rd failure");
    assert!(open.opened);
    assert_eq!(open.ts_s, 30);

    engine.set_external_ref("https:api", Some("issue#42".to_string()));
    assert!(engine.record("https:api", false, AlertSeverity::Critical, "timeout 4", 40, &policy).is_none());

    let close = engine
        .record("https:api", true, AlertSeverity::Critical, "200 ok", 50, &policy)
        .expect("must close on recovery");
    assert!(!close.opened);
    assert_eq!(close.external_ref.as_deref(), Some("issue#42"));

    assert!(engine.record("https:api", true, AlertSeverity::Critical, "200 ok", 60, &policy).is_none());
}

#[test]
fn alert_engine_multi_ok_recovery_hysteresis() {
    let mut engine = AlertEngine::new();
    let policy = AlertPolicy { open_after_failures: 2, close_after_ok: 2 };

    assert!(engine.record("node:a", false, AlertSeverity::Warn, "fail 1", 1, &policy).is_none());
    assert!(engine.record("node:a", false, AlertSeverity::Warn, "fail 2", 2, &policy).is_some());
    assert!(engine.record("node:a", true, AlertSeverity::Warn, "ok 1", 3, &policy).is_none());
    let closed = engine.record("node:a", true, AlertSeverity::Warn, "ok 2", 4, &policy).expect("must close on 2nd ok");
    assert!(!closed.opened);
}

#[test]
fn vantage_agreement_and_disagreement_detection() {
    let probe = |target: &str, vantage: &str, ok: bool| TargetProbeResult {
        target: target.to_string(),
        kind: "https".to_string(),
        vantage: vantage.to_string(),
        ok,
        rtt_ms: 40,
        status_code: if ok { Some(200) } else { None },
        error: if ok { None } else { Some("timeout".to_string()) },
        ts_s: 100,
    };

    let results = vec![
        probe("https://agree-ok", "gh-actions", true),
        probe("https://agree-ok", "vps-eu", true),
        probe("https://agree-down", "gh-actions", false),
        probe("https://agree-down", "vps-eu", false),
        probe("https://split", "gh-actions", true),
        probe("https://split", "vps-eu", false),
    ];

    let dis = detect_vantage_disagreements(&results);
    assert_eq!(dis.len(), 1);
    assert_eq!(dis[0].target, "https://split");
    assert_eq!(dis[0].ok_vantages, vec!["gh-actions"]);
    assert_eq!(dis[0].failed_vantages, vec!["vps-eu"]);
}

#[test]
fn evaluate_host_alerts_triggers_all_rules() {
    let mut frame = empty_frame();
    frame.cpu = Some(CpuSample { steal_pct: 30.0, run_delay_ms_per_s: 80.0, ..CpuSample::default() });
    frame.psi = Some(PsiSample {
        cpu: Some(PsiMetric { some_avg10: 25.0, ..PsiMetric::default() }),
        memory: Some(PsiMetric { some_avg10: 20.0, ..PsiMetric::default() }),
        io: Some(PsiMetric { some_avg10: 30.0, ..PsiMetric::default() }),
    });
    frame.canary = Some(CanarySummary {
        ts_ms: 1_000_000,
        ops_per_sec: 500.0,
        canary_ratio: 0.60,
        cpu_wall_ratio: 0.95,
        regime: "ipc_cache_contention".to_string(),
        mem_p50_ns: Some(90.0),
        mem_spread: Some(3.1),
        fsync_p50_ms: Some(40.0),
        degraded: true,
    });
    frame.mounts.push(MountSample {
        mountpoint: "/".to_string(),
        fs_type: "ext4".to_string(),
        device: "/dev/vda1".to_string(),
        total_bytes: 1_000,
        avail_bytes: 40,
        used_pct: 96.0,
        ..MountSample::default()
    });
    frame.health.recent_events.push(KmsgEvent {
        kind: KmsgKind::SoftLockup,
        severity: 2,
        seq: 1,
        ts_unix_s: 100,
        duration_ns: None,
        message: "watchdog: BUG: soft lockup - CPU#0 stuck".to_string(),
    });
    frame.health.recent_events.push(KmsgEvent {
        kind: KmsgKind::HrtimerStall,
        severity: 3,
        seq: 2,
        ts_unix_s: 100,
        duration_ns: Some(5_000_000),
        message: "hrtimer: interrupt took 5000000 ns".to_string(),
    });

    let cfg = HostThresholdConfig { monthly_quota_bytes: Some(1_000), ..HostThresholdConfig::default() };
    let mut engine = AlertEngine::new();

    let t1 = evaluate_host_alerts(&frame, 960, &cfg, &mut engine, 100);
    let k1: Vec<&str> = t1.iter().map(|t| t.key.as_str()).collect();
    assert!(k1.contains(&"host.kernel.soft_lockup"));
    assert!(k1.contains(&"host.kernel.hrtimer_stall"));

    assert!(evaluate_host_alerts(&frame, 960, &cfg, &mut engine, 110).is_empty());

    let t3 = evaluate_host_alerts(&frame, 960, &cfg, &mut engine, 120);
    let k3: Vec<&str> = t3.iter().map(|t| t.key.as_str()).collect();
    for expected in [
        "host.cpu.steal",
        "host.cpu.run_delay",
        "host.psi.cpu",
        "host.psi.memory",
        "host.psi.io",
        "host.canary.regression",
        "host.storage.fsync",
        "host.disk.space:/",
        "host.net.monthly_quota",
    ] {
        assert!(k3.contains(&expected), "missing alert key: {expected}");
    }
}
