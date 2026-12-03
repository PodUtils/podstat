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
        consecutive_ok: 0,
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

#[test]
fn open_read_only_reads_concurrently_and_pauses_writes() {
    let temp = TempDb::new("read-only");
    let mut writer = Store::open(temp.path()).expect("open writer");
    writer.upsert_metric_5m(&sample_metric("cpu.user", 1_700_000_000, None)).expect("seed metric");
    let alert_a = AlertState {
        key: "a:probe".into(),
        severity: AlertSeverity::Warn,
        active: true,
        consecutive_failures: 2,
        consecutive_ok: 1,
        opened_at_s: Some(1_700_000_000),
        last_change_s: 1_700_000_010,
        message: "probe degraded".into(),
        external_ref: None,
    };
    writer.save_alert(&alert_a).expect("seed alert");

    // Open read-only connection concurrently while writer remains open.
    let mut reader = Store::open_read_only(temp.path()).expect("open read-only");
    assert!(reader.writes_paused());
    assert_eq!(reader.check_disk_space(), None);
    assert!(reader.writes_paused());
    assert_eq!(reader.query_metric(RollupPeriod::FiveMin, "cpu.user", 10).expect("ro metric").len(), 1);
    assert_eq!(reader.query_alerts().expect("ro alerts"), vec![alert_a.clone()]);

    // Write attempts on read-only store pause cleanly without modifying rows.
    let ignored_alert = AlertState {
        key: "z:ignored".into(),
        severity: AlertSeverity::Critical,
        active: true,
        consecutive_failures: 9,
        consecutive_ok: 0,
        opened_at_s: Some(1_700_000_020),
        last_change_s: 1_700_000_020,
        message: "must not write".into(),
        external_ref: None,
    };
    reader.upsert_metric_5m(&sample_metric("cpu.user", 1_700_000_300, None)).expect("ro paused metric");
    reader.save_alert(&ignored_alert).expect("ro paused alert");
    reader.save_alerts_batch(&[&ignored_alert]).expect("ro paused batch");
    reader.checkpoint_and_vacuum().expect("ro paused checkpoint");
    assert_eq!(reader.query_alerts().expect("unchanged alerts"), vec![alert_a.clone()]);

    // Reader observes subsequent committed writes from the open writer.
    let alert_b = AlertState {
        key: "b:disk".into(),
        severity: AlertSeverity::Critical,
        active: false,
        consecutive_failures: 0,
        consecutive_ok: 4,
        opened_at_s: None,
        last_change_s: 1_700_000_050,
        message: "disk recovered".into(),
        external_ref: Some("gh#12".into()),
    };
    writer.save_alert(&alert_b).expect("writer alert b");
    assert_eq!(reader.query_alerts().expect("see alert b"), vec![alert_a, alert_b]);
}

#[test]
fn save_alerts_batch_preserves_consecutive_ok_and_migrates_legacy_alerts() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    store.save_alerts_batch(&[]).expect("empty batch");

    let first = AlertState {
        key: "alert:one".into(),
        severity: AlertSeverity::Warn,
        active: true,
        consecutive_failures: 2,
        consecutive_ok: 1,
        opened_at_s: Some(1_700_000_000),
        last_change_s: 1_700_000_060,
        message: "first alert".into(),
        external_ref: None,
    };
    let second = AlertState {
        key: "alert:two".into(),
        severity: AlertSeverity::Critical,
        active: false,
        consecutive_failures: 0,
        consecutive_ok: 5,
        opened_at_s: None,
        last_change_s: 1_700_000_120,
        message: "second recovered".into(),
        external_ref: Some("ref#2".into()),
    };
    store.save_alerts_batch(&[&first, &second]).expect("batch save");
    assert_eq!(store.query_alerts().expect("query batch"), vec![first.clone(), second.clone()]);

    let updated_first = AlertState { consecutive_ok: 3, active: false, ..first };
    store.save_alerts_batch(&[&updated_first]).expect("batch update");
    assert_eq!(store.query_alerts().expect("query updated"), vec![updated_first, second]);

    // Legacy DB with schema_version=1 but no consecutive_ok column migrates cleanly.
    let legacy = TempDb::new("legacy-alerts");
    std::fs::create_dir_all(legacy.path().parent().expect("parent")).expect("mkdir");
    {
        let conn = Connection::open(legacy.path()).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT NOT NULL) STRICT, WITHOUT ROWID;
             INSERT INTO meta (k, v) VALUES ('schema_version', '1');
             CREATE TABLE alerts (
                 key TEXT PRIMARY KEY,
                 severity TEXT NOT NULL,
                 active INTEGER NOT NULL,
                 consecutive_failures INTEGER NOT NULL,
                 opened_at_s INTEGER,
                 last_change_s INTEGER NOT NULL,
                 message TEXT NOT NULL,
                 external_ref TEXT
             ) STRICT, WITHOUT ROWID;
             INSERT INTO alerts (key, severity, active, consecutive_failures, opened_at_s, last_change_s, message, external_ref)
             VALUES ('legacy:key', 'warn', 1, 4, 1700000000, 1700000010, 'old row', NULL);",
        )
        .expect("seed legacy schema");
    }
    let migrated = Store::open(legacy.path()).expect("migrate legacy db");
    let rows = migrated.query_alerts().expect("query migrated alerts");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "legacy:key");
    assert_eq!(rows[0].consecutive_failures, 4);
    assert_eq!(rows[0].consecutive_ok, 0);
}

#[test]
fn save_baseline_and_canary_sanitize_non_finite_floats() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    store
        .save_baseline(1_700_000_000, f64::NAN, Some(f64::INFINITY), Some(f64::NEG_INFINITY))
        .expect("save non-finite baseline");
    let base = store.load_baseline().expect("load baseline").expect("baseline row");
    assert_eq!(base.ops_per_sec.to_bits(), 0.0_f64.to_bits());
    assert_eq!(base.mem_p50_ns, None);
    assert_eq!(base.fsync_p50_ms, None);

    store
        .record_canary(&CanarySummary {
            ts_ms: 1_700_000_600_000,
            ops_per_sec: f64::INFINITY,
            canary_ratio: f64::NAN,
            cpu_wall_ratio: f64::NEG_INFINITY,
            regime: "noisy".into(),
            mem_p50_ns: Some(f64::NAN),
            mem_spread: Some(f64::INFINITY),
            fsync_p50_ms: Some(1.25),
            degraded: true,
        })
        .expect("record non-finite canary");
    let hist = store.query_canary_history(5).expect("query canary");
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].ops_per_sec.to_bits(), 0.0_f64.to_bits());
    assert_eq!(hist[0].canary_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(hist[0].cpu_wall_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(hist[0].mem_p50_ns, None);
    assert_eq!(hist[0].mem_spread, None);
    assert!((hist[0].fsync_p50_ms.expect("finite fsync") - 1.25).abs() < f64::EPSILON);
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
