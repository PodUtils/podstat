// SPDX-License-Identifier: 0BSD
//! `vnstat` import, state persistence, WAL truncation, and disk-guard tests.

use crate::tests::{TempDb, sample_metric};
use crate::{ImportReport, RollupPeriod, Store, StoreError, days_from_civil, floor_5m, import_vnstat_db};
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertSeverity, AlertState};
use podstat_schema::telemetry::{KmsgEvent, KmsgKind};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn vnstat_v2_import_end_to_end_and_idempotent() {
    let src_tmp = TempDb::new("vnstat-src");
    std::fs::create_dir_all(src_tmp.path().parent().expect("parent")).expect("mkdir");
    create_synthetic_vnstat_db(src_tmp.path(), "1");

    let mut store = Store::open_in_memory().expect("dest store");
    let first = import_vnstat_db(&mut store, src_tmp.path()).expect("first import");
    assert_eq!(first, ImportReport { interfaces: 1, fiveminute: 2, hour: 1, day: 1, month: 1, year: 1, top: 1 });

    let ifaces = store.query_interfaces().expect("interfaces");
    assert_eq!(ifaces.len(), 1);
    assert_eq!(ifaces[0].name, "eth0");
    assert_eq!(ifaces[0].alias.as_deref(), Some("wan"));
    assert_eq!(ifaces[0].rx_total, 9_000_000);

    let month_ts = days_from_civil(2025, 3, 10) * 86_400;
    assert_eq!(store.query_monthly_bytes("eth0", month_ts).expect("monthly"), (500_000, 250_000));
    assert_eq!(store.query_net(RollupPeriod::FiveMin, Some("eth0"), 10).expect("5m").len(), 2);
    assert_eq!(store.query_net(RollupPeriod::Top, Some("eth0"), 10).expect("top").len(), 1);

    // Re-importing the same database inserts zero duplicate buckets.
    let second = import_vnstat_db(&mut store, src_tmp.path()).expect("second import");
    assert_eq!(second, ImportReport::default());

    let bad_tmp = TempDb::new("vnstat-bad");
    std::fs::create_dir_all(bad_tmp.path().parent().expect("parent")).expect("mkdir");
    create_synthetic_vnstat_db(bad_tmp.path(), "2");
    let err = import_vnstat_db(&mut store, bad_tmp.path()).expect_err("reject dbversion 2");
    assert!(matches!(err, StoreError::UnsupportedVnstatVersion(ref v) if v == "2"));
}

#[test]
fn kmsg_canary_alert_and_wal_checkpoint_persistence() {
    let temp = TempDb::new("state-wal");
    let mut store = Store::open(temp.path()).expect("open on-disk store");

    let ev1 = KmsgEvent {
        kind: KmsgKind::OomKill,
        severity: 3,
        seq: 10,
        ts_unix_s: 1_700_000_100,
        duration_ns: None,
        message: "Out of memory: Killed process 42".into(),
    };
    let ev2 = KmsgEvent {
        kind: KmsgKind::StorageError,
        severity: 2,
        seq: 11,
        ts_unix_s: 1_700_000_200,
        duration_ns: Some(12_000_000),
        message: "blk_update_request: I/O error".into(),
    };
    store.record_kmsg_event(&ev1).expect("ev1");
    store.record_kmsg_event(&ev2).expect("ev2");
    let events = store.query_kmsg_events(10).expect("query kmsg");
    assert_eq!(events, vec![ev2, ev1]);
    let (counts, last_ts) = store.query_kmsg_counts().expect("counts");
    assert_eq!(counts.get("oom_kill"), Some(&1));
    assert_eq!(last_ts.get("storage_error"), Some(&1_700_000_200));

    assert_eq!(store.load_baseline().expect("empty baseline"), None);
    store.save_baseline(1_700_000_000, 1_500_000.0, Some(38.0), Some(0.9)).expect("baseline");
    let base = store.load_baseline().expect("load baseline").expect("some baseline");
    assert_eq!(base.ts_s, 1_700_000_000);
    assert!((base.ops_per_sec - 1_500_000.0).abs() < f64::EPSILON);

    let canary = CanarySummary {
        ts_ms: 1_700_000_300_000,
        ops_per_sec: 1_450_000.0,
        canary_ratio: 0.96,
        cpu_wall_ratio: 0.99,
        regime: "healthy".into(),
        mem_p50_ns: Some(39.0),
        mem_spread: Some(1.08),
        fsync_p50_ms: Some(0.95),
        degraded: false,
    };
    store.record_canary(&canary).expect("canary");
    assert_eq!(store.query_canary_history(5).expect("history"), vec![canary]);

    let alert = AlertState {
        key: "host:steal".into(),
        severity: AlertSeverity::Critical,
        active: true,
        consecutive_failures: 3,
        opened_at_s: Some(1_700_000_050),
        last_change_s: 1_700_000_250,
        message: "CPU steal above 25%".into(),
        external_ref: Some("gh#99".into()),
    };
    store.save_alert(&alert).expect("alert");
    assert_eq!(store.query_alerts().expect("alerts"), vec![alert]);

    // Prefix lookup with underscore and latest-row selection.
    store.upsert_metric_5m(&sample_metric("cpu_steal", 1_700_000_000, None)).expect("m1");
    store.upsert_metric_5m(&sample_metric("cpu_steal", 1_700_000_300, None)).expect("m2");
    store.upsert_metric_5m(&sample_metric("mem_used", 1_700_000_300, None)).expect("m3");
    let latest_cpu = store.query_latest_metrics("cpu_").expect("latest cpu");
    assert_eq!(latest_cpu.len(), 1);
    assert_eq!(latest_cpu[0].series, "cpu_steal");
    assert_eq!(latest_cpu[0].ts_s, floor_5m(1_700_000_300));

    // WAL checkpoint truncates the sidecar WAL file to zero bytes.
    store.checkpoint_and_vacuum().expect("checkpoint");
    let mut wal_os = temp.path().as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_len = std::fs::metadata(Path::new(&wal_os)).map(|m| m.len()).unwrap_or(0);
    assert_eq!(wal_len, 0);
}

#[test]
fn disk_full_write_pause_guard() {
    let mut store = Store::open_in_memory().expect("store");
    let avail = Arc::new(AtomicU64::new(64 * 1024 * 1024));
    let probe = Arc::clone(&avail);
    store.set_free_space_checker(move |_| Some(probe.load(Ordering::Relaxed)));

    assert_eq!(store.check_disk_space(), Some(64 * 1024 * 1024));
    assert!(!store.writes_paused());
    store.upsert_metric_5m(&sample_metric("cpu.user", 1_700_000_000, None)).expect("write ok");

    avail.store(8 * 1024 * 1024, Ordering::Relaxed);
    assert_eq!(store.check_disk_space(), Some(8 * 1024 * 1024));
    assert!(store.writes_paused());

    // Writes pause cleanly without erroring, and reads continue to work.
    store.upsert_metric_5m(&sample_metric("cpu.user", 1_700_000_300, None)).expect("paused");
    let rows = store.query_metric(RollupPeriod::FiveMin, "cpu.user", 10).expect("read ok");
    assert_eq!(rows.len(), 1);

    avail.store(64 * 1024 * 1024, Ordering::Relaxed);
    assert_eq!(store.check_disk_space(), Some(64 * 1024 * 1024));
    assert!(!store.writes_paused());
    store.upsert_metric_5m(&sample_metric("cpu.user", 1_700_000_300, None)).expect("resumed");
    let rows = store.query_metric(RollupPeriod::FiveMin, "cpu.user", 10).expect("read resumed");
    assert_eq!(rows.len(), 2);
}

fn create_synthetic_vnstat_db(path: &Path, dbversion: &str) {
    let conn = Connection::open(path).expect("create synthetic vnstat");
    conn.execute_batch(
        "CREATE TABLE info (id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, value TEXT);
         CREATE TABLE interface (
             id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, alias TEXT, active INTEGER,
             created DATE, updated DATE, rxcounter INTEGER, txcounter INTEGER,
             rxtotal INTEGER, txtotal INTEGER
         );
         CREATE TABLE fiveminute (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);
         CREATE TABLE hour (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);
         CREATE TABLE day (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);
         CREATE TABLE month (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);
         CREATE TABLE year (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);
         CREATE TABLE top (id INTEGER PRIMARY KEY, interface INTEGER, date DATE, rx INTEGER, tx INTEGER);",
    )
    .expect("vnstat ddl");
    conn.execute("INSERT INTO info (name, value) VALUES ('dbversion', ?1)", [dbversion]).expect("insert version");
    conn.execute_batch(
        "INSERT INTO interface (id, name, alias, active, created, updated, rxtotal, txtotal)
             VALUES (1, 'eth0', 'wan', 1, '2025-01-01 00:00:00', '2025-03-10 12:00:00', 9000000, 4500000);
         INSERT INTO fiveminute (interface, date, rx, tx) VALUES (1, '2025-03-10 11:55:00', 1000, 500);
         INSERT INTO fiveminute (interface, date, rx, tx) VALUES (1, '2025-03-10 12:00:00', 2000, 1000);
         INSERT INTO hour (interface, date, rx, tx) VALUES (1, '2025-03-10 12:00:00', 20000, 10000);
         INSERT INTO day (interface, date, rx, tx) VALUES (1, '2025-03-10', 100000, 50000);
         INSERT INTO month (interface, date, rx, tx) VALUES (1, '2025-03-01', 500000, 250000);
         INSERT INTO year (interface, date, rx, tx) VALUES (1, '2025-01-01', 9000000, 4500000);
         INSERT INTO top (interface, date, rx, tx) VALUES (1, '2025-03-10', 100000, 50000);",
    )
    .expect("seed vnstat");
}
