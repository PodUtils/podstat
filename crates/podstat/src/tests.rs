// SPDX-License-Identifier: 0BSD
//! Unit and end-to-end integration tests for the `podstat` CLI binary.

use crate::cli::{Cli, Command, DaemonArgs};
use crate::daemon::run_daemon;
use crate::export::{escape_label, render_openmetrics};
use crate::paths::{DaemonConfig, resolve_db_path_with};
use crate::render::{render_net_rollups_text, render_net_view_text, render_summary_text};
use crate::render_extra::{render_alerts_text, render_info_text};
use crate::render_sys::{render_cpu_view_text, render_health_view_text, render_io_view_text, render_mem_view_text};
use crate::service::build_service_unit;
use clap::Parser;
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertSeverity, AlertState, HeartbeatV1};
use podstat_schema::telemetry::{
    CpuSample, DiskSample, HealthSummary, KmsgEvent, KmsgKind, MemSample, MountSample, NetInterfaceSample, PsiMetric,
    PsiSample, TelemetryFrame,
};
use podstat_schema::{SCHEMA_HEARTBEAT_V1, SCHEMA_SNAPSHOT_V1};
use podstat_store::{MetricBucketUpdate, NetBucketUpdate, RollupPeriod, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn sample_frame() -> TelemetryFrame {
    let mut counts = BTreeMap::new();
    counts.insert("soft_lockup".to_string(), 1);
    TelemetryFrame {
        schema: SCHEMA_SNAPSHOT_V1.to_string(),
        node_id: "node-alpha".to_string(),
        seq: 7,
        ts_ms: 1_733_000_000_000,
        uptime_s: 90_060.0,
        collectors: BTreeMap::new(),
        net: vec![NetInterfaceSample {
            ifindex: 2,
            name: "eth0".to_string(),
            oper_up: true,
            link_speed_mbps: Some(1_000),
            mtu: 1_500,
            rx_bytes: 1_048_576,
            tx_bytes: 524_288,
            rx_packets: 1_000,
            tx_packets: 500,
            rx_drops: 0,
            tx_drops: 0,
            rx_errors: 0,
            tx_errors: 0,
            rx_bps: 125_000.0,
            tx_bps: 62_500.0,
            rx_pps: 100.0,
            tx_pps: 50.0,
        }],
        cpu: Some(CpuSample {
            user_pct: 12.5,
            system_pct: 3.5,
            idle_pct: 79.0,
            iowait_pct: 1.0,
            steal_pct: 4.0,
            run_delay_ms_per_s: 8.5,
            load1: 0.42,
            load5: 0.35,
            load15: 0.28,
            runnable_tasks: 2,
            total_tasks: 120,
            ..CpuSample::default()
        }),
        psi: Some(PsiSample {
            cpu: Some(PsiMetric { some_avg10: 1.25, ..PsiMetric::default() }),
            memory: Some(PsiMetric { some_avg10: 0.5, ..PsiMetric::default() }),
            io: Some(PsiMetric { some_avg10: 2.0, ..PsiMetric::default() }),
        }),
        disks: vec![DiskSample {
            name: "vda".to_string(),
            read_iops: 15.0,
            write_iops: 40.0,
            read_bps: 65_536.0,
            write_bps: 131_072.0,
            await_ms: 3.4,
            util_pct: 18.2,
            ..DiskSample::default()
        }],
        mounts: vec![MountSample {
            mountpoint: "/".to_string(),
            fs_type: "ext4".to_string(),
            device: "/dev/vda1".to_string(),
            total_bytes: 100_000_000_000,
            avail_bytes: 60_000_000_000,
            used_pct: 40.0,
            ..MountSample::default()
        }],
        mem: Some(MemSample {
            total_bytes: 8 * 1_073_741_824,
            available_bytes: 5 * 1_073_741_824,
            used_bytes: 3 * 1_073_741_824,
            swap_total_bytes: 1_073_741_824,
            swap_free_bytes: 1_073_741_824,
            ..MemSample::default()
        }),
        canary: Some(CanarySummary {
            ts_ms: 1_733_000_000_000,
            ops_per_sec: 1_200_000.0,
            canary_ratio: 0.94,
            cpu_wall_ratio: 0.99,
            regime: "healthy".to_string(),
            mem_p50_ns: Some(42.0),
            mem_spread: Some(1.3),
            fsync_p50_ms: Some(1.8),
            degraded: false,
        }),
        health: HealthSummary {
            kmsg_available: true,
            kmsg_note: None,
            counts,
            last_ts_s: BTreeMap::from([("soft_lockup".to_string(), 1_733_000_000)]),
            recent_events: vec![],
            active_alerts: vec![],
            degraded: true,
        },
        ext: BTreeMap::new(),
    }
}

#[test]
fn cli_parses_all_subcommands_and_flags() {
    let cases: &[&[&str]] = &[
        &["podstat"],
        &["podstat", "-5", "--json", "--limit", "12"],
        &["podstat", "-H"],
        &["podstat", "-d"],
        &["podstat", "-m"],
        &["podstat", "-y"],
        &["podstat", "-t"],
        &["podstat", "-l", "--limit", "2"],
        &["podstat", "--net"],
        &["podstat", "--net", "eth0", "--json"],
        &["podstat", "--cpu"],
        &["podstat", "--io"],
        &["podstat", "--mem"],
        &["podstat", "--health"],
        &["podstat", "info", "--json"],
        &["podstat", "alerts", "--json"],
        &["podstat", "export", "--prometheus"],
        &["podstat", "bench", "--quick", "--save-baseline"],
        &["podstat", "daemon", "--once", "--interval", "5", "--canary"],
        &["podstat", "run", "--config", "probe.toml", "--state", "state.json", "--json"],
        &["podstat", "import-vnstat", "/var/lib/vnstat/vnstat.db"],
        &["podstat", "service", "render", "--scope", "system"],
        &["podstat", "man", "--no-pager"],
    ];

    for argv in cases {
        let parsed = Cli::try_parse_from(*argv);
        assert!(parsed.is_ok(), "failed to parse {argv:?}: {:?}", parsed.err());
    }

    let net_eth0 = Cli::try_parse_from(["podstat", "--net", "eth0"]).expect("parse --net eth0");
    assert_eq!(net_eth0.net.as_deref(), Some("eth0"));

    let daemon_cli = Cli::try_parse_from(["podstat", "daemon", "--once", "--canary"]).expect("parse daemon");
    assert!(matches!(daemon_cli.command, Some(Command::Daemon(DaemonArgs { once: true, canary: true, .. }))));
}

#[test]
fn cli_resolve_db_path_precedence() {
    let no_env = |_: &str| -> Option<PathBuf> { None };

    let explicit = resolve_db_path_with(Some(Path::new("/custom/p.db")), true, true, no_env);
    assert_eq!(explicit, PathBuf::from("/custom/p.db"));

    let root = resolve_db_path_with(None, true, false, no_env);
    assert_eq!(root, PathBuf::from("/var/lib/podstat/podstat.db"));

    let writable = resolve_db_path_with(None, false, true, no_env);
    assert_eq!(writable, PathBuf::from("/var/lib/podstat/podstat.db"));

    let xdg = resolve_db_path_with(None, false, false, |k| match k {
        "XDG_STATE_HOME" => Some(PathBuf::from("/xdg/state")),
        "HOME" => Some(PathBuf::from("/home/user")),
        _ => None,
    });
    assert_eq!(xdg, PathBuf::from("/xdg/state/podstat/podstat.db"));

    let home = resolve_db_path_with(None, false, false, |k| match k {
        "HOME" => Some(PathBuf::from("/home/user")),
        _ => None,
    });
    assert_eq!(home, PathBuf::from("/home/user/.local/state/podstat/podstat.db"));

    let tmp = resolve_db_path_with(None, false, false, no_env);
    assert!(tmp.ends_with(Path::new("podstat/podstat.db")));
}

#[test]
fn cli_daemon_config_toml_and_quota() {
    let toml_text = r#"
node_id = "edge-01"
interval_s = 15
monthly_quota_gib = 1000.0
include_ifaces = ["eth*"]
"#;
    let cfg = DaemonConfig::from_toml_str(toml_text).expect("parse daemon config");
    assert_eq!(cfg.effective_node_id(), "edge-01");
    assert_eq!(cfg.interval_s, 15);
    let thresholds = cfg.effective_thresholds();
    assert_eq!(thresholds.monthly_quota_bytes, Some(1000 * 1_073_741_824));
}

#[test]
fn cli_render_openmetrics_complete() {
    let frame = sample_frame();
    let text = render_openmetrics(&frame, None);

    for expected in [
        "# TYPE podstat_up gauge\npodstat_up 1",
        "podstat_net_rx_bytes_total{iface=\"eth0\"} 1048576",
        "podstat_net_tx_bytes_total{iface=\"eth0\"} 524288",
        "podstat_net_rx_bps{iface=\"eth0\"} 125000.00",
        "podstat_net_tx_bps{iface=\"eth0\"} 62500.00",
        "podstat_cpu_percent{mode=\"user\"} 12.500",
        "podstat_cpu_steal_percent 4.000",
        "podstat_cpu_run_delay_ms_per_sec 8.500",
        "podstat_psi_some_avg10{resource=\"cpu\"} 1.250",
        "podstat_mem_used_bytes 3221225472",
        "podstat_mem_available_bytes 5368709120",
        "podstat_disk_await_ms{device=\"vda\"} 3.400",
        "podstat_disk_util_percent{device=\"vda\"} 18.200",
        "podstat_mount_used_percent{mountpoint=\"/\"} 40.000",
        "podstat_kmsg_events_total{kind=\"soft_lockup\"} 1",
        "podstat_canary_ratio 0.9400",
        "podstat_active_alerts 0",
        "podstat_degraded 1",
    ] {
        assert!(text.contains(expected), "missing expected Prometheus line: {expected}\n{text}");
    }
    assert!(!text.contains("# EOF"), "Prometheus 0.0.4 output should not emit # EOF");
    assert_eq!(escape_label("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
}

#[test]
fn cli_service_render_user_and_system() {
    let prog = Path::new("/usr/local/bin/podstat");
    let user_db = Path::new("/home/alice/.local/state/podstat/podstat.db");
    let user_unit = build_service_unit("user", prog, user_db).expect("build user unit");
    let user_text = pod_unit::systemd::render(&user_unit).expect("render user unit");
    assert!(
        user_text.contains("ExecStart=/usr/local/bin/podstat daemon --db /home/alice/.local/state/podstat/podstat.db")
    );
    assert!(user_text.contains("AF_NETLINK"));
    assert!(pod_unit::systemd::audit(&user_text, false).is_empty());

    let sys_db = Path::new("/var/lib/podstat/podstat.db");
    let sys_unit = build_service_unit("system", prog, sys_db).expect("build system unit");
    let sys_text = pod_unit::systemd::render(&sys_unit).expect("render system unit");
    assert!(sys_text.contains("DynamicUser=yes"));
    assert!(sys_text.contains("StateDirectory=podstat"));
    assert!(sys_text.contains("AF_NETLINK"));
    assert!(pod_unit::systemd::audit(&sys_text, true).is_empty());
}

#[test]
fn cli_end_to_end_store_query_rendering() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let ts_s = 1_733_000_100;
    store
        .upsert_net(&NetBucketUpdate {
            iface: "eth0".to_string(),
            ts_s,
            rx_bytes: 2_097_152,
            tx_bytes: 1_048_576,
            rx_packets: 2_000,
            tx_packets: 1_000,
            rx_drops: 0,
            tx_drops: 0,
            rx_p95_bps: 200_000,
            tx_p95_bps: 100_000,
            rx_max_bps: 250_000,
            tx_max_bps: 125_000,
        })
        .expect("upsert net");
    store
        .upsert_metric_5m(&MetricBucketUpdate {
            series: "cpu.steal".to_string(),
            ts_s,
            count: 30,
            sum: 120.0,
            min: 1.0,
            p50: 3.5,
            p95: 7.0,
            p99: 9.0,
            max: 10.0,
            sketch_blob: None,
        })
        .expect("upsert metric");
    store
        .record_kmsg_event(&KmsgEvent {
            kind: KmsgKind::SoftLockup,
            severity: 2,
            seq: 42,
            ts_unix_s: ts_s,
            duration_ns: None,
            message: "watchdog: BUG: soft lockup - CPU#0 stuck for 22s".to_string(),
        })
        .expect("record kmsg");
    store
        .save_alert(&AlertState {
            key: "host.cpu.steal".to_string(),
            severity: AlertSeverity::Warn,
            active: true,
            consecutive_failures: 3,
            consecutive_ok: 0,
            opened_at_s: Some(ts_s),
            last_change_s: ts_s,
            message: "cpu steal 14.0%".to_string(),
            external_ref: None,
        })
        .expect("save alert");

    let frame = sample_frame();
    let ifaces = store.query_interfaces().expect("query ifaces");
    let five_m = store.query_net(RollupPeriod::FiveMin, None, 10).expect("query 5m");
    let metrics = store.query_latest_metrics("cpu.").expect("query metrics");
    let (kcounts, klast) = store.query_kmsg_counts().expect("query kmsg counts");
    let kevents = store.query_kmsg_events(10).expect("query kmsg events");
    let alerts = store.query_alerts().expect("query alerts");

    let summary = render_summary_text(&frame, &ifaces, frame.canary.as_ref(), &alerts, true);
    assert!(summary.contains("node=node-alpha"));
    assert!(summary.contains("eth0"));
    assert!(summary.contains("host.cpu.steal"));

    let net_5m_text = render_net_rollups_text(RollupPeriod::FiveMin, &five_m, None);
    assert!(net_5m_text.contains("2.00 MiB"));

    let net_view = render_net_view_text(&ifaces, &frame.net, &five_m, &[], &[], &[], &[], Some("eth0"));
    assert!(net_view.contains("Interface summary: eth0"));

    let cpu_view = render_cpu_view_text(&frame, RollupPeriod::FiveMin, &metrics, &[]);
    assert!(cpu_view.contains("cpu.steal"));

    let io_view = render_io_view_text(&frame, RollupPeriod::FiveMin, &[], &[]);
    assert!(io_view.contains("vda"));

    let mem_view = render_mem_view_text(&frame, RollupPeriod::FiveMin, &[]);
    assert!(mem_view.contains("vmstat"));

    let health_view = render_health_view_text(&frame, &kcounts, &klast, &kevents, &alerts);
    assert!(health_view.contains("soft_lockup"));
    assert!(health_view.contains("host.cpu.steal"));

    let alerts_text = render_alerts_text(&alerts);
    assert!(alerts_text.contains("OPEN"));

    let info_text = render_info_text(&podstat_sysinfo::hostinfo::collect_host_info());
    assert!(info_text.contains("Host:"));
}

#[test]
fn cli_daemon_once_end_to_end() {
    let temp = pod_core::files::new_temp_dir(&std::env::temp_dir(), "podstat-cli-test").expect("create temp dir");
    let db_path = temp.join("podstat.db");
    let hb_path = temp.join("heartbeat.json");
    let prom_path = temp.join("metrics.prom");
    let prog_path = temp.join("progress.json");
    let cfg_path = temp.join("daemon.toml");

    std::fs::write(&prog_path, r#"{"podsnap": 12, "podrepl": 3}"#).expect("write progress");
    let toml_cfg = format!("node_id = \"test-node\"\nprogress_file = {:?}\n", prog_path.display().to_string());
    std::fs::write(&cfg_path, toml_cfg).expect("write daemon config");

    let args = DaemonArgs {
        config: Some(cfg_path),
        interval: None,
        once: true,
        textfile: Some(prom_path.clone()),
        control_socket: None,
        heartbeat_out: Some(hb_path.clone()),
        canary: false,
    };

    run_daemon(&db_path, &args, false).expect("run daemon --once");

    assert!(db_path.exists(), "database file should exist");
    assert!(hb_path.exists(), "heartbeat file should exist");
    assert!(prom_path.exists(), "textfile should exist");

    let hb_raw = std::fs::read_to_string(&hb_path).expect("read heartbeat");
    let hb: HeartbeatV1 = serde_json::from_str(&hb_raw).expect("parse heartbeat json");
    assert_eq!(hb.schema, SCHEMA_HEARTBEAT_V1);
    assert_eq!(hb.node, "test-node");
    assert!(hb.health.is_some());
    let progress = hb.progress.expect("progress map");
    assert_eq!(progress.get("podsnap"), Some(&12));
    assert_eq!(progress.get("podrepl"), Some(&3));

    let prom_raw = std::fs::read_to_string(&prom_path).expect("read textfile");
    assert!(prom_raw.contains("podstat_up 1"));
    assert!(prom_raw.contains("podstat_active_alerts"));
    assert!(!prom_raw.contains("# EOF"));

    let _ = std::fs::remove_dir_all(&temp);
}
