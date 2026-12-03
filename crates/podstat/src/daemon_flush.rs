// SPDX-License-Identifier: 0BSD
//! Rollup flushing, DDSketch merging, textfile writing, and store checkpointing for the daemon.

use crate::export::render_openmetrics;
use crate::paths::atomic_write;
use podstat_core::{CounterDeltaTracker, DdSketch, NetRawCounters, SmallRing, TelemetrySink};
use podstat_schema::SCHEMA_HEARTBEAT_V1;
use podstat_schema::prober::HeartbeatV1;
use podstat_schema::telemetry::TelemetryFrame;
use podstat_store::{MetricBucketUpdate, NetBucketUpdate, RetentionPolicy, RollupPeriod, Store};
use podstat_sysinfo::compact_node_health;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Built-in sink that writes unified `HeartbeatV1` JSON atomically on each emitted tick.
pub struct HeartbeatSink {
    pub node_id: String,
    pub out_path: PathBuf,
    pub progress_file: Option<PathBuf>,
}

impl TelemetrySink for HeartbeatSink {
    fn name(&self) -> &'static str {
        "heartbeat_file"
    }

    fn emit(&mut self, frame: &TelemetryFrame) -> Result<(), String> {
        let progress = self
            .progress_file
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<BTreeMap<String, u64>>(&s).ok());
        let hb = HeartbeatV1 {
            schema: SCHEMA_HEARTBEAT_V1.to_string(),
            node: self.node_id.clone(),
            seq: frame.seq,
            sent_at_s: frame.ts_ms.div_euclid(1_000),
            progress,
            health: Some(compact_node_health(frame)),
        };
        let body = serde_json::to_vec_pretty(&hb).map_err(|e| format!("serialize heartbeat failed: {e}"))?;
        atomic_write(&self.out_path, &body)
    }
}

/// Per-interface byte, packet, and rate accumulator within an active 5-minute bucket.
#[derive(Debug, Default)]
pub struct NetAccum {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_bps_ring: SmallRing,
    pub tx_bps_ring: SmallRing,
}

/// Counts of rows flushed during one rollup write cycle.
#[derive(Debug, Default)]
pub struct FlushCounts {
    pub net_rows: usize,
    pub metric_series: usize,
}

/// Feed interface counters into the daemon delta tracker and active 5m accumulators.
pub fn accumulate_net(
    delta_tracker: &mut CounterDeltaTracker,
    net_accums: &mut BTreeMap<String, NetAccum>,
    boot_time_s: Option<i64>,
    frame: &TelemetryFrame,
    ts_ms: i64,
) {
    for iface in &frame.net {
        let raw = NetRawCounters {
            ifindex: iface.ifindex,
            name: iface.name.clone(),
            rx_bytes: iface.rx_bytes,
            tx_bytes: iface.tx_bytes,
            rx_packets: iface.rx_packets,
            tx_packets: iface.tx_packets,
            rx_drops: iface.rx_drops,
            tx_drops: iface.tx_drops,
            rx_errors: iface.rx_errors,
            tx_errors: iface.tx_errors,
        };
        if let Some(delta) = delta_tracker.update("daemon", ts_ms, boot_time_s, &raw, None) {
            let acc = net_accums.entry(delta.name).or_default();
            acc.rx_bytes = acc.rx_bytes.saturating_add(delta.rx_bytes);
            acc.tx_bytes = acc.tx_bytes.saturating_add(delta.tx_bytes);
            acc.rx_packets = acc.rx_packets.saturating_add(delta.rx_packets);
            acc.tx_packets = acc.tx_packets.saturating_add(delta.tx_packets);
            acc.rx_drops = acc.rx_drops.saturating_add(delta.rx_drops);
            acc.tx_drops = acc.tx_drops.saturating_add(delta.tx_drops);
            if delta.rx_bps.is_finite() && delta.rx_bps >= 0.0 {
                acc.rx_bps_ring.push(delta.rx_bps);
            }
            if delta.tx_bps.is_finite() && delta.tx_bps >= 0.0 {
                acc.tx_bps_ring.push(delta.tx_bps);
            }
        }
    }
}

/// Push scalar CPU, PSI, memory, and disk telemetry values into active 5m quantile rings.
pub fn accumulate_metrics(metric_rings: &mut BTreeMap<String, SmallRing>, frame: &TelemetryFrame) {
    let mut push = |name: &str, value: f64| {
        metric_rings.entry(name.to_string()).or_default().push(value);
    };
    if let Some(cpu) = &frame.cpu {
        push("cpu.user", cpu.user_pct);
        push("cpu.sys", cpu.system_pct);
        push("cpu.iowait", cpu.iowait_pct);
        push("cpu.steal", cpu.steal_pct);
        push("cpu.run_delay", cpu.run_delay_ms_per_s);
    }
    if let Some(psi) = &frame.psi {
        if let Some(m) = &psi.cpu {
            push("psi.cpu.some", m.some_avg10);
        }
        if let Some(m) = &psi.memory {
            push("psi.mem.some", m.some_avg10);
        }
        if let Some(m) = &psi.io {
            push("psi.io.some", m.some_avg10);
        }
    }
    if let Some(mem) = &frame.mem
        && mem.total_bytes > 0
    {
        let used_pct = (mem.used_bytes as f64 / mem.total_bytes as f64) * 100.0;
        push("mem.used_pct", used_pct.clamp(0.0, 100.0));
    }
    for disk in &frame.disks {
        push(&format!("disk.{}.await_ms", disk.name), disk.await_ms);
        push(&format!("disk.{}.util_pct", disk.name), disk.util_pct);
    }
}

/// Flush accumulated network deltas and metric rings into SQLite rollups and optional textfile.
pub fn flush_rollups(
    store: &mut Store,
    net_accums: &mut BTreeMap<String, NetAccum>,
    metric_rings: &mut BTreeMap<String, SmallRing>,
    bucket_ts: i64,
    textfile: Option<&Path>,
    latest_frame: Option<&TelemetryFrame>,
) -> Result<FlushCounts, String> {
    store.check_disk_space();
    let mut counts = FlushCounts::default();

    if !net_accums.is_empty() {
        let updates: Vec<NetBucketUpdate> = net_accums
            .iter()
            .map(|(iface, acc)| {
                let rx_s = acc.rx_bps_ring.summary();
                let tx_s = acc.tx_bps_ring.summary();
                NetBucketUpdate {
                    iface: iface.clone(),
                    ts_s: bucket_ts,
                    rx_bytes: acc.rx_bytes,
                    tx_bytes: acc.tx_bytes,
                    rx_packets: acc.rx_packets,
                    tx_packets: acc.tx_packets,
                    rx_drops: acc.rx_drops,
                    tx_drops: acc.tx_drops,
                    rx_p95_bps: f64_to_u64(rx_s.p95),
                    tx_p95_bps: f64_to_u64(tx_s.p95),
                    rx_max_bps: f64_to_u64(rx_s.max),
                    tx_max_bps: f64_to_u64(tx_s.max),
                }
            })
            .collect();
        counts.net_rows = updates.len();
        store.upsert_net_batch(&updates).map_err(|e| format!("flush net rollups: {e}"))?;
        net_accums.clear();
    }

    let mut five_min_updates = Vec::new();
    let mut higher_sketches: Vec<(String, DdSketch)> = Vec::new();
    for (series, ring) in metric_rings.iter_mut() {
        if ring.is_empty() {
            continue;
        }
        let summary = ring.summary();
        let sum = ring.sum();
        let sketch = ring.to_ddsketch();
        five_min_updates.push(MetricBucketUpdate {
            series: series.clone(),
            ts_s: bucket_ts,
            count: summary.count,
            sum,
            min: summary.min,
            p50: summary.p50,
            p95: summary.p95,
            p99: summary.p99,
            max: summary.max,
            sketch_blob: None,
        });
        higher_sketches.push((series.clone(), sketch));
        ring.reset();
    }
    prune_vanished_disk_rings(metric_rings, latest_frame);

    counts.metric_series = five_min_updates.len();
    if !five_min_updates.is_empty() {
        store
            .upsert_metric_batch(RollupPeriod::FiveMin, &five_min_updates)
            .map_err(|e| format!("flush metric_5m: {e}"))?;
        merge_higher_metric_rollups(store, &higher_sketches, bucket_ts)?;
    }

    if let (Some(path), Some(frame)) = (textfile, latest_frame) {
        let text = render_openmetrics(frame, Some(store));
        atomic_write(path, text.as_bytes())?;
    }

    Ok(counts)
}

fn merge_higher_metric_rollups(
    store: &mut Store,
    sketches: &[(String, DdSketch)],
    bucket_ts: i64,
) -> Result<(), String> {
    for period in [RollupPeriod::Hour, RollupPeriod::Day, RollupPeriod::Month] {
        let mut updates = Vec::with_capacity(sketches.len());
        for (series, new_sketch) in sketches {
            let mut merged = store
                .query_metric_sketch(period, series, bucket_ts)
                .ok()
                .flatten()
                .and_then(|blob| DdSketch::decode(&blob).ok())
                .unwrap_or_default();
            merged.merge(new_sketch);
            let s = merged.summary();
            updates.push(MetricBucketUpdate {
                series: series.clone(),
                ts_s: bucket_ts,
                count: s.count,
                sum: merged.sum,
                min: s.min,
                p50: s.p50,
                p95: s.p95,
                p99: s.p99,
                max: s.max,
                sketch_blob: Some(merged.encode()),
            });
        }
        store.upsert_metric_batch(period, &updates).map_err(|e| format!("flush metric rollup {period:?}: {e}"))?;
    }
    Ok(())
}

/// Enforce retention bounds and truncate the SQLite WAL file cleanly.
pub fn checkpoint_store(store: &mut Store) -> Result<(), String> {
    store.prune(&RetentionPolicy::default()).map_err(|e| format!("prune store: {e}"))?;
    store.checkpoint_and_vacuum().map_err(|e| format!("checkpoint store: {e}"))?;
    Ok(())
}

fn f64_to_u64(v: f64) -> u64 {
    if v.is_finite() && v > 0.0 { v.round().clamp(0.0, u64::MAX as f64) as u64 } else { 0 }
}

fn prune_vanished_disk_rings(metric_rings: &mut BTreeMap<String, SmallRing>, latest_frame: Option<&TelemetryFrame>) {
    match latest_frame {
        Some(frame) => {
            let active_disks: HashSet<&str> = frame.disks.iter().map(|d| d.name.as_str()).collect();
            metric_rings.retain(|series, ring| {
                if !ring.is_empty() {
                    return true;
                }
                let Some(rest) = series.strip_prefix("disk.") else {
                    return true;
                };
                let dev = rest.rsplit_once('.').map_or(rest, |(d, _)| d);
                active_disks.contains(dev)
            });
        }
        None => {
            metric_rings.retain(|series, ring| !series.starts_with("disk.") || !ring.is_empty());
        }
    }
}
