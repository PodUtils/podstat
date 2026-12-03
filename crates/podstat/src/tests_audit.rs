// SPDX-License-Identifier: 0BSD
//! Audit regression tests for CLI interval override, read-only views, OpenMetrics alerts, and flushes.

use crate::cli::{Cli, Command, DaemonArgs};
use crate::daemon_flush::{NetAccum, accumulate_metrics, accumulate_net, flush_rollups};
use crate::export::render_openmetrics;
use crate::paths::{DaemonConfig, resolve_db_path_for_read_with};
use crate::render_extra::render_probe_report_text;
use crate::views::open_store_if_exists;
use clap::Parser;
use podstat_core::{CounterDeltaTracker, SmallRing};
use podstat_schema::prober::{AlertSeverity, AlertState, ProbeReportV1};
use podstat_schema::telemetry::{DiskSample, HealthSummary, NetInterfaceSample, TelemetryFrame};
use podstat_schema::{SCHEMA_PROBE_V1, SCHEMA_SNAPSHOT_V1};
use podstat_store::{MetricBucketUpdate, NetBucketUpdate, RollupPeriod, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn minimal_healthy_frame() -> TelemetryFrame {
    TelemetryFrame {
        schema: SCHEMA_SNAPSHOT_V1.to_string(),
        node_id: "audit-node".to_string(),
        seq: 1,
        ts_ms: 1_733_000_000_000,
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
fn cli_daemon_interval_override() {
    let temp = pod_core::files::new_temp_dir(&std::env::temp_dir(), "podstat-interval-test").expect("create temp dir");
    let cfg_path = temp.join("daemon.toml");
    std::fs::write(&cfg_path, "interval_s = 30\n").expect("write daemon.toml");

    // Omitted --interval preserves daemon.toml interval_s = 30.
    let parsed_default = Cli::try_parse_from(["podstat", "daemon"]).expect("parse daemon default");
    let Command::Daemon(mut args) = parsed_default.command.expect("daemon command") else {
        panic!("expected daemon command");
    };
    assert_eq!(args.interval, None);
    args.config = Some(cfg_path.clone());
    let from_toml = DaemonConfig::load_with_args(&args).expect("load toml config");
    assert_eq!(from_toml.interval_s, 30);

    // Explicit --interval 10 overrides daemon.toml interval_s = 30.
    let parsed_override = Cli::try_parse_from(["podstat", "daemon", "--interval", "10"]).expect("parse override");
    let Command::Daemon(mut override_args) = parsed_override.command.expect("daemon command") else {
        panic!("expected daemon command");
    };
    assert_eq!(override_args.interval, Some(10));
    override_args.config = Some(cfg_path);
    let overridden = DaemonConfig::load_with_args(&override_args).expect("load override config");
    assert_eq!(overridden.interval_s, 10);

    // Neither config nor --interval falls back to default 10s.
    let default_args = DaemonArgs {
        config: None,
        interval: None,
        once: false,
        textfile: None,
        control_socket: None,
        heartbeat_out: None,
        canary: false,
    };
    let defaults = DaemonConfig::load_with_args(&default_args).expect("load defaults");
    assert_eq!(defaults.interval_s, 10);

    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn cli_openmetrics_reflects_store_alerts() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let frame = minimal_healthy_frame();

    let clean = render_openmetrics(&frame, Some(&store));
    assert!(clean.contains("podstat_active_alerts 0\n"), "{clean}");
    assert!(clean.contains("podstat_degraded 0\n"), "{clean}");
    assert!(!clean.contains("podstat_kmsg_events_total"), "empty kmsg family must be omitted\n{clean}");
    assert!(!clean.contains("# EOF"), "Prometheus 0.0.4 output must omit # EOF\n{clean}");

    store
        .save_alert(&AlertState {
            key: "host.cpu.steal".to_string(),
            severity: AlertSeverity::Critical,
            active: true,
            consecutive_failures: 3,
            consecutive_ok: 0,
            opened_at_s: Some(1_733_000_000),
            last_change_s: 1_733_000_000,
            message: "cpu steal 32.0%".to_string(),
            external_ref: None,
        })
        .expect("save active alert");
    store
        .save_alert(&AlertState {
            key: "host.psi.cpu".to_string(),
            severity: AlertSeverity::Warn,
            active: false,
            consecutive_failures: 0,
            consecutive_ok: 5,
            opened_at_s: None,
            last_change_s: 1_733_000_000,
            message: "psi cpu ok".to_string(),
            external_ref: None,
        })
        .expect("save inactive alert");

    let with_alert = render_openmetrics(&frame, Some(&store));
    assert!(with_alert.contains("podstat_active_alerts 1\n"), "{with_alert}");
    assert!(with_alert.contains("podstat_degraded 1\n"), "{with_alert}");
}

#[test]
fn cli_read_only_view_does_not_fail_on_readonly_db() {
    let temp = pod_core::files::new_temp_dir(&std::env::temp_dir(), "podstat-ro-test").expect("create temp dir");
    let db_path = temp.join("podstat.db");
    let ts_s = 1_733_000_100;

    {
        let mut store = Store::open(&db_path).expect("create store");
        store
            .upsert_net(&NetBucketUpdate {
                iface: "eth0".to_string(),
                ts_s,
                rx_bytes: 10_000,
                tx_bytes: 5_000,
                rx_packets: 100,
                tx_packets: 50,
                rx_drops: 0,
                tx_drops: 0,
                rx_p95_bps: 8_000,
                tx_p95_bps: 4_000,
                rx_max_bps: 12_000,
                tx_max_bps: 6_000,
            })
            .expect("upsert net");
        store
            .upsert_metric_5m(&MetricBucketUpdate {
                series: "mem.used_pct".to_string(),
                ts_s,
                count: 5,
                sum: 250.0,
                min: 48.0,
                p50: 50.0,
                p95: 52.0,
                p99: 52.0,
                max: 52.0,
                sketch_blob: None,
            })
            .expect("upsert mem metric");
        store.checkpoint_and_vacuum().expect("checkpoint db");
    }

    let mut perms = std::fs::metadata(&db_path).expect("db metadata").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&db_path, perms).expect("set db readonly");

    let ro = open_store_if_exists(&db_path).expect("open read-only db").expect("store present");
    assert!(ro.writes_paused(), "read-only store must pause writes");
    let net_rows = ro.query_net(RollupPeriod::FiveMin, None, 10).expect("query net ro");
    assert_eq!(net_rows.len(), 1);
    assert_eq!(net_rows[0].rx_p95_bps, 8_000);
    assert_eq!(net_rows[0].rx_max_bps, 12_000);
    let mem_rows = ro.query_metric(RollupPeriod::FiveMin, "mem.used_pct", 10).expect("query mem ro");
    assert_eq!(mem_rows.len(), 1);
    drop(ro);

    // Verify read-only path precedence prefers readable system DB when no explicit flag is set.
    let no_env = |_: &str| -> Option<PathBuf> { None };
    assert_eq!(resolve_db_path_for_read_with(None, true, no_env), PathBuf::from("/var/lib/podstat/podstat.db"));
    assert_eq!(
        resolve_db_path_for_read_with(Some(Path::new("/custom/read.db")), true, no_env),
        PathBuf::from("/custom/read.db")
    );
    assert_eq!(
        resolve_db_path_for_read_with(None, false, |k| match k {
            "XDG_STATE_HOME" => Some(PathBuf::from("/xdg/state")),
            _ => None,
        }),
        PathBuf::from("/xdg/state/podstat/podstat.db")
    );

    let mut writable_perms = std::fs::metadata(&db_path).expect("db metadata").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    writable_perms.set_readonly(false);
    let _ = std::fs::set_permissions(&db_path, writable_perms);
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn cli_flush_tracks_net_p95_max_and_prunes_vanished_disks() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let mut tracker = CounterDeltaTracker::new();
    let mut net_accums: BTreeMap<String, NetAccum> = BTreeMap::new();
    let mut metric_rings: BTreeMap<String, SmallRing> = BTreeMap::new();

    let mut f0 = minimal_healthy_frame();
    f0.net.push(NetInterfaceSample { ifindex: 2, name: "eth0".to_string(), ..NetInterfaceSample::default() });
    f0.disks.push(DiskSample { name: "vda".to_string(), await_ms: 1.5, util_pct: 10.0, ..DiskSample::default() });
    f0.disks.push(DiskSample { name: "vdb".to_string(), await_ms: 2.0, util_pct: 20.0, ..DiskSample::default() });
    accumulate_net(&mut tracker, &mut net_accums, Some(100), &f0, 1_733_000_000_000);
    accumulate_metrics(&mut metric_rings, &f0);

    // Push several ticks with varying rates so p95 < max.
    let mut rx_total = 0u64;
    let mut tx_total = 0u64;
    for (idx, (rx_inc, tx_inc)) in
        [(1_000u64, 500u64), (2_000, 1_000), (3_000, 1_500), (100_000, 50_000)].into_iter().enumerate()
    {
        rx_total += rx_inc;
        tx_total += tx_inc;
        let mut f = minimal_healthy_frame();
        f.net.push(NetInterfaceSample {
            ifindex: 2,
            name: "eth0".to_string(),
            rx_bytes: rx_total,
            tx_bytes: tx_total,
            ..NetInterfaceSample::default()
        });
        f.disks.push(DiskSample { name: "vda".to_string(), await_ms: 1.5, util_pct: 10.0, ..DiskSample::default() });
        let ts_ms = 1_733_000_000_000 + ((idx as i64 + 1) * 1_000);
        accumulate_net(&mut tracker, &mut net_accums, Some(100), &f, ts_ms);
        accumulate_metrics(&mut metric_rings, &f);
    }

    // Latest frame no longer has vdb; flush must prune disk.vdb.* keys while keeping disk.vda.*.
    let mut latest = minimal_healthy_frame();
    latest.disks.push(DiskSample { name: "vda".to_string(), ..DiskSample::default() });
    let counts = flush_rollups(&mut store, &mut net_accums, &mut metric_rings, 1_733_000_100, None, Some(&latest))
        .expect("flush rollups");
    assert_eq!(counts.net_rows, 1);

    let rows = store.query_net(RollupPeriod::FiveMin, Some("eth0"), 5).expect("query flushed net");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rx_max_bps, 100_000);
    assert!(rows[0].rx_p95_bps < rows[0].rx_max_bps && rows[0].rx_p95_bps > 3_000);
    assert!(metric_rings.contains_key("disk.vda.await_ms"));
    assert!(!metric_rings.contains_key("disk.vdb.await_ms"));
}

#[test]
fn cli_probe_report_renders_sink_errors() {
    let report = ProbeReportV1 {
        schema: SCHEMA_PROBE_V1.to_string(),
        vantage: "eu-1".to_string(),
        ts_s: 1_733_000_000,
        probes: Vec::new(),
        heartbeats: Vec::new(),
        disagreements: Vec::new(),
        transitions: Vec::new(),
        sink_errors: vec!["webhook failed: HTTP 503".to_string()],
        ok: true,
    };
    let text = render_probe_report_text(&report);
    assert!(text.contains("sink_error webhook failed: HTTP 503"), "{text}");
}
