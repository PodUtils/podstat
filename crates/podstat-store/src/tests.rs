// SPDX-License-Identifier: 0BSD
//! Calendar, 1-year rollup disk-budget, and retention pruning tests for `podstat-store`.

use crate::{
    MetricBucketUpdate, NetBucketUpdate, RetentionPolicy, RollupPeriod, Store, civil_from_days, days_from_civil,
    floor_5m, floor_day, floor_hour, floor_month, floor_year, parse_sqlite_datetime,
};
use podstat_schema::bench::CanarySummary;
use podstat_schema::telemetry::{KmsgEvent, KmsgKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) struct TempDb {
    dir: PathBuf,
    path: PathBuf,
}

impl TempDb {
    pub(crate) fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("podstat-store-test-{}-{id}", std::process::id()));
        let path = dir.join(format!("{label}.db"));
        Self { dir, path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(crate) fn sample_metric(series: &str, ts_s: i64, sketch_blob: Option<Vec<u8>>) -> MetricBucketUpdate {
    MetricBucketUpdate {
        series: series.into(),
        ts_s,
        count: 10,
        sum: 250.0,
        min: 10.0,
        p50: 24.0,
        p95: 42.0,
        p99: 48.0,
        max: 50.0,
        sketch_blob,
    }
}

#[test]
fn civil_calendar_and_floor_helpers() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(civil_from_days(0), (1970, 1, 1));

    for (y, m, d) in [(2000, 2, 29), (2024, 2, 29), (2025, 12, 31), (2100, 3, 1)] {
        let days = days_from_civil(y, m, d);
        assert_eq!(civil_from_days(days), (y, m, d));
    }

    // 2024-02-29 14:37:52 UTC
    let ts = days_from_civil(2024, 2, 29) * 86_400 + 14 * 3_600 + 37 * 60 + 52;
    assert_eq!(floor_5m(ts), ts - (2 * 60 + 52));
    assert_eq!(floor_hour(ts), ts - (37 * 60 + 52));
    assert_eq!(floor_day(ts), days_from_civil(2024, 2, 29) * 86_400);
    assert_eq!(floor_month(ts), days_from_civil(2024, 2, 1) * 86_400);
    assert_eq!(floor_year(ts), days_from_civil(2024, 1, 1) * 86_400);

    assert_eq!(parse_sqlite_datetime("2024-02-29 14:37:52").expect("parse full"), ts);
    assert_eq!(parse_sqlite_datetime("2024-02-29").expect("parse date"), days_from_civil(2024, 2, 29) * 86_400);
    assert_eq!(parse_sqlite_datetime("2024-02-29T14:37:52Z").expect("parse iso"), ts);
    assert!(parse_sqlite_datetime("2025-02-29 00:00:00").is_err());
}

#[test]
fn one_year_rollup_disk_budget_under_20_mib() {
    let temp = TempDb::new("one-year");
    let mut store = Store::open(temp.path()).expect("open on-disk store");

    let start_ts = days_from_civil(2025, 1, 1) * 86_400;
    let end_ts = start_ts + 365 * 86_400;
    let nics = ["eth0", "eth1", "wg0", "pod0"];

    let mut net_updates = Vec::with_capacity(nics.len() * (365 + 200 + 600));
    for (nic_idx, &iface) in nics.iter().enumerate() {
        let scale = (nic_idx as u64) + 1;
        for day in 0..365_i64 {
            net_updates.push(NetBucketUpdate {
                iface: iface.into(),
                ts_s: start_ts + day * 86_400 + 43_200,
                rx_bytes: 50_000_000 * scale + (day as u64) * 1_000,
                tx_bytes: 25_000_000 * scale,
                rx_packets: 40_000 * scale,
                tx_packets: 20_000 * scale,
                rx_drops: 1,
                tx_drops: 0,
                rx_p95_bps: 8_000_000 * scale,
                tx_p95_bps: 4_000_000 * scale,
                rx_max_bps: 10_000_000 * scale,
                tx_max_bps: 5_000_000 * scale,
            });
        }
        for hour in 0..200_i64 {
            net_updates.push(NetBucketUpdate {
                iface: iface.into(),
                ts_s: end_ts - (200 - hour) * 3_600,
                rx_bytes: 2_000_000 * scale,
                tx_bytes: 1_000_000 * scale,
                rx_packets: 1_500 * scale,
                tx_packets: 750 * scale,
                rx_drops: 0,
                tx_drops: 0,
                rx_p95_bps: 3_000_000 * scale,
                tx_p95_bps: 1_500_000 * scale,
                rx_max_bps: 4_000_000 * scale,
                tx_max_bps: 2_000_000 * scale,
            });
        }
        for tick in 0..600_i64 {
            net_updates.push(NetBucketUpdate {
                iface: iface.into(),
                ts_s: end_ts - (600 - tick) * 300,
                rx_bytes: 200_000 * scale,
                tx_bytes: 100_000 * scale,
                rx_packets: 200 * scale,
                tx_packets: 100 * scale,
                rx_drops: 0,
                tx_drops: 0,
                rx_p95_bps: 600_000 * scale,
                tx_p95_bps: 300_000 * scale,
                rx_max_bps: 800_000 * scale,
                tx_max_bps: 400_000 * scale,
            });
        }
    }
    store.upsert_net_batch(&net_updates).expect("batch net insert");

    let sketch_sample = vec![0xAB_u8; 160];
    let mut m_5m = Vec::with_capacity(25 * 600);
    let mut m_hour = Vec::with_capacity(25 * 200);
    let mut m_day = Vec::with_capacity(25 * 70);
    let mut m_month = Vec::with_capacity(25 * 12);

    for s_idx in 0..25_usize {
        let name = format!("sys.metric_{s_idx:02}");
        for i in 0..600_i64 {
            m_5m.push(sample_metric(&name, end_ts - (600 - i) * 300, Some(sketch_sample.clone())));
        }
        for i in 0..200_i64 {
            m_hour.push(sample_metric(&name, end_ts - (200 - i) * 3_600, Some(sketch_sample.clone())));
        }
        for i in 0..70_i64 {
            m_day.push(sample_metric(&name, end_ts - (70 - i) * 86_400, Some(sketch_sample.clone())));
        }
        for m in 1..=12_u32 {
            let month_ts = days_from_civil(2025, m, 1) * 86_400;
            m_month.push(sample_metric(&name, month_ts, Some(sketch_sample.clone())));
        }
    }
    store.upsert_metric_batch(RollupPeriod::FiveMin, &m_5m).expect("insert metric_5m");
    store.upsert_metric_batch(RollupPeriod::Hour, &m_hour).expect("insert metric_hour");
    store.upsert_metric_batch(RollupPeriod::Day, &m_day).expect("insert metric_day");
    store.upsert_metric_batch(RollupPeriod::Month, &m_month).expect("insert metric_month");

    for seq in 0..2_050_u64 {
        store
            .record_kmsg_event(&KmsgEvent {
                kind: KmsgKind::SoftLockup,
                severity: 4,
                seq,
                ts_unix_s: start_ts + (seq as i64) * 60,
                duration_ns: Some(25_000_000),
                message: format!("watchdog lockup seq {seq}"),
            })
            .expect("insert kmsg");
    }
    for i in 0..1_050_i64 {
        store
            .record_canary(&CanarySummary {
                ts_ms: (start_ts + i * 300) * 1_000,
                ops_per_sec: 1_250_000.0,
                canary_ratio: 0.99,
                cpu_wall_ratio: 0.98,
                regime: "healthy".into(),
                mem_p50_ns: Some(42.5),
                mem_spread: Some(1.12),
                fsync_p50_ms: Some(0.85),
                degraded: false,
            })
            .expect("insert canary");
    }

    store.prune(&RetentionPolicy::default()).expect("prune store");
    store.checkpoint_and_vacuum().expect("checkpoint and vacuum");

    assert_eq!(store.query_interfaces().expect("ifaces").len(), 4);
    assert_eq!(store.query_net(RollupPeriod::FiveMin, Some("eth0"), 1_000).expect("5m").len(), 576);
    assert_eq!(store.query_net(RollupPeriod::Hour, Some("eth0"), 1_000).expect("hr").len(), 168);
    assert_eq!(store.query_net(RollupPeriod::Day, Some("eth0"), 1_000).expect("day").len(), 60);
    assert_eq!(store.query_net(RollupPeriod::Top, Some("eth0"), 100).expect("top").len(), 20);
    assert_eq!(store.query_net(RollupPeriod::Year, Some("eth0"), 100).expect("yr").len(), 1);
    assert_eq!(store.query_metric(RollupPeriod::FiveMin, "sys.metric_00", 1_000).expect("m5m").len(), 576);
    assert_eq!(store.query_metric(RollupPeriod::Hour, "sys.metric_00", 1_000).expect("mhr").len(), 168);
    assert_eq!(store.query_metric(RollupPeriod::Day, "sys.metric_00", 1_000).expect("mday").len(), 60);
    assert_eq!(store.query_metric(RollupPeriod::Month, "sys.metric_00", 1_000).expect("mmo").len(), 12);
    assert_eq!(store.query_kmsg_events(5_000).expect("kmsg").len(), 2_000);
    assert_eq!(store.query_canary_history(5_000).expect("canary").len(), 1_000);

    // metric_5m strips sketch BLOBs; metric_hour preserves them.
    let latest_5m_ts = end_ts - 300;
    let latest_hr_ts = end_ts - 3_600;
    assert_eq!(store.query_metric_sketch(RollupPeriod::FiveMin, "sys.metric_00", latest_5m_ts).expect("s5"), None);
    assert_eq!(
        store.query_metric_sketch(RollupPeriod::Hour, "sys.metric_00", latest_hr_ts).expect("sh"),
        Some(sketch_sample)
    );

    let disk_bytes = store.db_file_bytes();
    assert!(disk_bytes > 0, "on-disk database must have non-zero size");
    assert!(disk_bytes < 20 * 1024 * 1024, "1-year DB size {disk_bytes} bytes exceeded 20 MiB budget");
}

#[test]
fn retention_pruning_preserves_year_and_top_20() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let mut updates = Vec::new();

    // 70 distinct months across 6 years (2020..=2025).
    for idx in 0..70_u32 {
        let year = 2020 + i64::from(idx / 12);
        let month = (idx % 12) + 1;
        let ts_s = days_from_civil(year, month, 15) * 86_400;
        updates.push(NetBucketUpdate {
            iface: "eth0".into(),
            ts_s,
            rx_bytes: u64::from(idx + 1) * 1_000,
            tx_bytes: 500,
            rx_packets: 10,
            tx_packets: 5,
            rx_drops: 0,
            tx_drops: 0,
            rx_p95_bps: 80,
            tx_p95_bps: 40,
            rx_max_bps: 100,
            tx_max_bps: 50,
        });
    }
    store.upsert_net_batch(&updates).expect("insert 70 months");
    store.prune(&RetentionPolicy::default()).expect("prune");

    assert_eq!(store.query_net(RollupPeriod::Month, Some("eth0"), 100).expect("months").len(), 60);
    assert_eq!(store.query_net(RollupPeriod::Day, Some("eth0"), 100).expect("days").len(), 60);
    assert_eq!(store.query_net(RollupPeriod::Year, Some("eth0"), 100).expect("years").len(), 6);

    let top = store.query_net(RollupPeriod::Top, Some("eth0"), 100).expect("top");
    assert_eq!(top.len(), 20);
    assert_eq!(top[0].rx_bytes, 70_000);
    assert_eq!(top[19].rx_bytes, 51_000);
}

#[test]
fn net_bucket_tracks_distinct_p95_and_max_bps() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let ts = days_from_civil(2025, 6, 1) * 86_400 + 300;
    store
        .upsert_net(&NetBucketUpdate {
            iface: "eth0".into(),
            ts_s: ts,
            rx_bytes: 1_000,
            tx_bytes: 500,
            rx_packets: 10,
            tx_packets: 5,
            rx_drops: 0,
            tx_drops: 0,
            rx_p95_bps: 1_200,
            tx_p95_bps: 600,
            rx_max_bps: 5_000,
            tx_max_bps: 2_500,
        })
        .expect("first net upsert");
    store
        .upsert_net(&NetBucketUpdate {
            iface: "eth0".into(),
            ts_s: ts + 60,
            rx_bytes: 2_000,
            tx_bytes: 1_000,
            rx_packets: 20,
            tx_packets: 10,
            rx_drops: 1,
            tx_drops: 0,
            rx_p95_bps: 2_400,
            tx_p95_bps: 1_100,
            rx_max_bps: 3_000,
            tx_max_bps: 4_000,
        })
        .expect("second net upsert");

    let rows = store.query_net(RollupPeriod::FiveMin, Some("eth0"), 10).expect("query 5m");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rx_bytes, 3_000);
    assert_eq!(rows[0].tx_bytes, 1_500);
    assert_eq!(rows[0].rx_p95_bps, 2_400);
    assert_eq!(rows[0].tx_p95_bps, 1_100);
    assert_eq!(rows[0].rx_max_bps, 5_000);
    assert_eq!(rows[0].tx_max_bps, 4_000);
}

#[test]
fn metric_5m_conflict_merges_counts_sums_and_bounds() {
    let mut store = Store::open_in_memory().expect("in-memory store");
    let ts = 1_700_000_100;
    store
        .upsert_metric_5m(&MetricBucketUpdate {
            series: "cpu.steal".into(),
            ts_s: ts,
            count: 10,
            sum: 100.0,
            min: 5.0,
            p50: 10.0,
            p95: 18.0,
            p99: 20.0,
            max: 22.0,
            sketch_blob: None,
        })
        .expect("first flush");
    store
        .upsert_metric_5m(&MetricBucketUpdate {
            series: "cpu.steal".into(),
            ts_s: ts + 30,
            count: 30,
            sum: 600.0,
            min: 2.0,
            p50: 20.0,
            p95: 35.0,
            p99: 40.0,
            max: 45.0,
            sketch_blob: None,
        })
        .expect("second flush");

    let rows = store.query_metric(RollupPeriod::FiveMin, "cpu.steal", 10).expect("query 5m");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].count, 40);
    assert!((rows[0].mean - 17.5).abs() < 1e-9);
    assert!((rows[0].min - 2.0).abs() < 1e-9);
    assert!((rows[0].p50 - 17.5).abs() < 1e-9);
    assert!((rows[0].p95 - 35.0).abs() < 1e-9);
    assert!((rows[0].p99 - 40.0).abs() < 1e-9);
    assert!((rows[0].max - 45.0).abs() < 1e-9);
}

#[test]
fn sanitize_f64_handles_non_finite_values() {
    use crate::rollup::{sanitize_f64, sanitize_opt_f64};

    assert!((sanitize_f64(42.5) - 42.5).abs() < f64::EPSILON);
    assert_eq!(sanitize_f64(f64::NAN).to_bits(), 0.0_f64.to_bits());
    assert_eq!(sanitize_f64(f64::INFINITY).to_bits(), 0.0_f64.to_bits());
    assert_eq!(sanitize_f64(f64::NEG_INFINITY).to_bits(), 0.0_f64.to_bits());
    assert!((sanitize_opt_f64(Some(3.25)).expect("finite opt") - 3.25).abs() < f64::EPSILON);
    assert_eq!(sanitize_opt_f64(Some(f64::NAN)), None);
    assert_eq!(sanitize_opt_f64(Some(f64::INFINITY)), None);
    assert_eq!(sanitize_opt_f64(None), None);

    let mut store = Store::open_in_memory().expect("in-memory store");
    store
        .upsert_metric_5m(&MetricBucketUpdate {
            series: "cpu.nan_guard".into(),
            ts_s: 1_700_000_000,
            count: 2,
            sum: f64::NAN,
            min: f64::NEG_INFINITY,
            p50: f64::NAN,
            p95: f64::INFINITY,
            p99: f64::NAN,
            max: f64::INFINITY,
            sketch_blob: None,
        })
        .expect("non-finite metric upsert must succeed on STRICT table");
    let rows = store.query_metric(RollupPeriod::FiveMin, "cpu.nan_guard", 5).expect("query");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].mean.to_bits(), 0.0_f64.to_bits());
    assert_eq!(rows[0].min.to_bits(), 0.0_f64.to_bits());
    assert_eq!(rows[0].p50.to_bits(), 0.0_f64.to_bits());
    assert_eq!(rows[0].p95.to_bits(), 0.0_f64.to_bits());
    assert_eq!(rows[0].p99.to_bits(), 0.0_f64.to_bits());
    assert_eq!(rows[0].max.to_bits(), 0.0_f64.to_bits());
}
