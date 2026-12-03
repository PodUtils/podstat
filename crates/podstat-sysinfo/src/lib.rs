// SPDX-License-Identifier: 0BSD
//! Pure-Rust Linux host telemetry collectors, kernel stall watchdog,
//! and structured hardware/software hostinfo.

pub mod cpu;
pub mod disk;
pub mod hostinfo;
pub mod kmsg;
pub mod mem;
pub mod net;
pub mod netlink;

pub use podstat_schema as schema;

use podstat_schema::prober::CompactNodeHealth;
use podstat_schema::telemetry::{HealthSummary, KmsgEvent, TelemetryFrame};
use podstat_schema::{CollectorStatus, SCHEMA_SNAPSHOT_V1};
use std::collections::BTreeMap;

const MAX_RECENT_KMSG: usize = 64;
const KMSG_RECENT_WINDOW_S: i64 = 900;

/// Stateful tick collector producing complete `TelemetryFrame` snapshots.
pub struct LiveHostCollector {
    prev_ts_ms: Option<i64>,
    prev_cpu: Option<cpu::RawProcStat>,
    prev_schedstat: Option<cpu::RawSchedstat>,
    prev_cgroup: Option<(u64, u64)>,
    prev_disks: BTreeMap<String, disk::RawDiskStat>,
    prev_vmstat: Option<mem::RawVmStat>,
    prev_net: BTreeMap<String, net::RawNetDev>,
    kmsg: kmsg::KmsgWatcher,
    kmsg_counts: BTreeMap<String, u64>,
    kmsg_last_ts_s: BTreeMap<String, i64>,
    recent_kmsg: Vec<KmsgEvent>,
}

impl Default for LiveHostCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHostCollector {
    /// Create a collector and open `/dev/kmsg` positioned at the ring tail.
    pub fn new() -> Self {
        let boot_time_s = cpu::read_proc_stat().map_or(0, |s| s.btime);
        Self {
            prev_ts_ms: None,
            prev_cpu: None,
            prev_schedstat: None,
            prev_cgroup: None,
            prev_disks: BTreeMap::new(),
            prev_vmstat: None,
            prev_net: BTreeMap::new(),
            kmsg: kmsg::KmsgWatcher::open(boot_time_s, true),
            kmsg_counts: BTreeMap::new(),
            kmsg_last_ts_s: BTreeMap::new(),
            recent_kmsg: Vec::new(),
        }
    }

    /// Collect one full telemetry frame with explicit per-subsystem `CollectorStatus`.
    pub fn sample(
        &mut self,
        node_id: &str,
        seq: u64,
        ts_ms: i64,
        include_globs: &[String],
        exclude_globs: &[String],
    ) -> TelemetryFrame {
        let dt_s = self.prev_ts_ms.map_or(0.0, |prev| (ts_ms.saturating_sub(prev).max(0) as f64) / 1000.0);
        self.prev_ts_ms = Some(ts_ms);

        let mut collectors = BTreeMap::new();
        let net_samples = self.collect_net_tick(dt_s, include_globs, exclude_globs, &mut collectors);
        let cpu_sample = self.collect_cpu_tick(dt_s, &mut collectors);
        let psi_sample = match cpu::collect_psi() {
            Some(psi) => {
                collectors.insert("psi".to_string(), CollectorStatus::Ok);
                Some(psi)
            }
            None => {
                collectors.insert(
                    "psi".to_string(),
                    CollectorStatus::Unavailable { reason: "linux /proc/pressure not available".to_string() },
                );
                None
            }
        };
        let disk_samples = self.collect_disk_tick(dt_s, &mut collectors);
        let mounts = disk::collect_mounts();
        collectors.insert(
            "mounts".to_string(),
            if cfg!(target_os = "linux") {
                CollectorStatus::Ok
            } else {
                CollectorStatus::Unavailable { reason: "mounts require linux".to_string() }
            },
        );
        let mem_sample = self.collect_mem_tick(dt_s, &mut collectors);
        let health = self.collect_kmsg_tick(ts_ms / 1_000, &mut collectors);

        TelemetryFrame {
            schema: SCHEMA_SNAPSHOT_V1.to_string(),
            node_id: node_id.to_string(),
            seq,
            ts_ms,
            uptime_s: hostinfo::read_uptime_s(),
            collectors,
            net: net_samples,
            cpu: cpu_sample,
            psi: psi_sample,
            disks: disk_samples,
            mounts,
            mem: mem_sample,
            canary: None,
            health,
            ext: BTreeMap::new(),
        }
    }

    fn collect_net_tick(
        &mut self,
        dt_s: f64,
        include_globs: &[String],
        exclude_globs: &[String],
        collectors: &mut BTreeMap<String, CollectorStatus>,
    ) -> Vec<podstat_schema::telemetry::NetInterfaceSample> {
        match net::collect_net_raw() {
            Ok(raw_list) => {
                collectors.insert("net".to_string(), CollectorStatus::Ok);
                let mut samples = Vec::new();
                let mut next_prev = BTreeMap::new();
                for curr in raw_list {
                    if !net::should_include_iface(&curr.name, include_globs, exclude_globs) {
                        continue;
                    }
                    let prev = self.prev_net.get(&curr.name);
                    samples.push(net::compute_net_sample(prev, &curr, dt_s));
                    next_prev.insert(curr.name.clone(), curr);
                }
                self.prev_net = next_prev;
                samples
            }
            Err(err) => {
                let status = if err.kind() == std::io::ErrorKind::Unsupported {
                    CollectorStatus::Unavailable { reason: err.to_string() }
                } else {
                    CollectorStatus::Error { message: err.to_string() }
                };
                collectors.insert("net".to_string(), status);
                Vec::new()
            }
        }
    }

    fn collect_cpu_tick(
        &mut self,
        dt_s: f64,
        collectors: &mut BTreeMap<String, CollectorStatus>,
    ) -> Option<podstat_schema::telemetry::CpuSample> {
        match cpu::read_proc_stat() {
            Ok(curr) => {
                collectors.insert("cpu".to_string(), CollectorStatus::Ok);
                let loadavg = cpu::read_proc_loadavg();
                let curr_sched = cpu::read_proc_schedstat();
                let run_delay = match (&self.prev_schedstat, &curr_sched) {
                    (Some(p), Some(c)) => cpu::compute_run_delay_ms_per_s(p, c, dt_s),
                    _ => 0.0,
                };
                self.prev_schedstat = curr_sched;

                let curr_cg = cpu::read_cgroup_cpu_stat();
                let cg_delta = match (self.prev_cgroup, curr_cg) {
                    (Some((p_nr, p_us)), Some((c_nr, c_us))) => {
                        Some((c_nr.saturating_sub(p_nr), c_us.saturating_sub(p_us)))
                    }
                    _ => None,
                };
                self.prev_cgroup = curr_cg;

                let sample = match &self.prev_cpu {
                    Some(prev) => cpu::compute_cpu_sample(prev, &curr, dt_s, loadavg, run_delay, cg_delta),
                    None => cpu::compute_cpu_sample(&curr, &curr, 0.0, loadavg, 0.0, None),
                };
                self.prev_cpu = Some(curr);
                Some(sample)
            }
            Err(reason) => {
                let status = if cfg!(target_os = "linux") {
                    CollectorStatus::Error { message: reason }
                } else {
                    CollectorStatus::Unavailable { reason }
                };
                collectors.insert("cpu".to_string(), status);
                None
            }
        }
    }

    fn collect_disk_tick(
        &mut self,
        dt_s: f64,
        collectors: &mut BTreeMap<String, CollectorStatus>,
    ) -> Vec<podstat_schema::telemetry::DiskSample> {
        match disk::collect_disk_raw() {
            Ok(raw_list) => {
                collectors.insert("disk".to_string(), CollectorStatus::Ok);
                let mut samples = Vec::new();
                let mut next_prev = BTreeMap::new();
                for curr in raw_list {
                    if let Some(prev) = self.prev_disks.get(&curr.name) {
                        samples.push(disk::compute_disk_sample(prev, &curr, dt_s));
                    } else {
                        samples.push(disk::compute_disk_sample(&curr, &curr, 0.0));
                    }
                    next_prev.insert(curr.name.clone(), curr);
                }
                self.prev_disks = next_prev;
                samples
            }
            Err(err) => {
                let status = if err.kind() == std::io::ErrorKind::Unsupported {
                    CollectorStatus::Unavailable { reason: err.to_string() }
                } else {
                    CollectorStatus::Error { message: err.to_string() }
                };
                collectors.insert("disk".to_string(), status);
                Vec::new()
            }
        }
    }

    fn collect_mem_tick(
        &mut self,
        dt_s: f64,
        collectors: &mut BTreeMap<String, CollectorStatus>,
    ) -> Option<podstat_schema::telemetry::MemSample> {
        match mem::read_proc_meminfo() {
            Ok(mem_raw) => {
                collectors.insert("mem".to_string(), CollectorStatus::Ok);
                let curr_vm = mem::read_proc_vmstat().unwrap_or_default();
                let zswap = mem::collect_zswap(self.prev_vmstat.as_ref(), &curr_vm);
                let sample = mem::compute_mem_sample(&mem_raw, self.prev_vmstat.as_ref(), &curr_vm, dt_s, zswap);
                self.prev_vmstat = Some(curr_vm);
                Some(sample)
            }
            Err(err) => {
                let status = if err.kind() == std::io::ErrorKind::Unsupported {
                    CollectorStatus::Unavailable { reason: err.to_string() }
                } else {
                    CollectorStatus::Error { message: err.to_string() }
                };
                collectors.insert("mem".to_string(), status);
                None
            }
        }
    }

    fn ingest_kmsg_events(&mut self, new_events: Vec<KmsgEvent>, now_s: i64) {
        for ev in new_events {
            let key = ev.kind.as_str().to_string();
            *self.kmsg_counts.entry(key.clone()).or_insert(0) += 1;
            self.kmsg_last_ts_s.insert(key, ev.ts_unix_s);
            self.recent_kmsg.push(ev);
        }
        self.recent_kmsg.retain(|ev| now_s.saturating_sub(ev.ts_unix_s) <= KMSG_RECENT_WINDOW_S);
        if self.recent_kmsg.len() > MAX_RECENT_KMSG {
            let excess = self.recent_kmsg.len() - MAX_RECENT_KMSG;
            self.recent_kmsg.drain(..excess);
        }
    }

    fn collect_kmsg_tick(&mut self, now_s: i64, collectors: &mut BTreeMap<String, CollectorStatus>) -> HealthSummary {
        let new_events = self.kmsg.poll();
        self.ingest_kmsg_events(new_events, now_s);
        if self.kmsg.is_available() {
            collectors.insert("kmsg".to_string(), CollectorStatus::Ok);
        } else {
            collectors.insert(
                "kmsg".to_string(),
                CollectorStatus::Unavailable { reason: self.kmsg.note().unwrap_or("kmsg unavailable").to_string() },
            );
        }
        HealthSummary {
            kmsg_available: self.kmsg.is_available(),
            kmsg_note: self.kmsg.note().map(ToString::to_string),
            counts: self.kmsg_counts.clone(),
            last_ts_s: self.kmsg_last_ts_s.clone(),
            recent_events: self.recent_kmsg.clone(),
            active_alerts: Vec::new(),
            degraded: !self.recent_kmsg.is_empty(),
        }
    }
}

/// Derive a `CompactNodeHealth` heartbeat summary from one `TelemetryFrame`.
pub fn compact_node_health(frame: &TelemetryFrame) -> CompactNodeHealth {
    let steal_pct = frame.cpu.as_ref().map_or(0.0, |c| c.steal_pct);
    let run_delay_ms_per_s = frame.cpu.as_ref().map_or(0.0, |c| c.run_delay_ms_per_s);
    let psi_cpu_some_10 = frame.psi.as_ref().and_then(|p| p.cpu.as_ref()).map_or(0.0, |c| c.some_avg10);
    let canary_ratio = frame.canary.as_ref().map(|c| c.canary_ratio);
    let kmsg_errors: u64 = frame.health.counts.values().copied().sum();
    let disk_min_avail_pct = frame
        .mounts
        .iter()
        .filter(|m| m.total_bytes > 0)
        .map(|m| ((m.avail_bytes as f64) * 100.0 / (m.total_bytes as f64)).clamp(0.0, 100.0))
        .reduce(f64::min);
    let active_alerts: Vec<String> =
        frame.health.active_alerts.iter().filter(|a| a.active).map(|a| a.key.clone()).collect();
    let degraded = frame.health.degraded || !active_alerts.is_empty();

    CompactNodeHealth {
        steal_pct,
        psi_cpu_some_10,
        run_delay_ms_per_s,
        canary_ratio,
        kmsg_errors,
        disk_min_avail_pct,
        degraded,
        active_alerts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_collector_produces_valid_frame() {
        let mut collector = LiveHostCollector::new();
        let frame = collector.sample("node-1", 1, 1_700_000_000_000, &[], &[]);
        assert_eq!(frame.schema, SCHEMA_SNAPSHOT_V1);
        assert_eq!(frame.node_id, "node-1");
        assert_eq!(frame.seq, 1);
        for key in ["net", "cpu", "psi", "disk", "mounts", "mem", "kmsg"] {
            assert!(frame.collectors.contains_key(key), "missing status for {key}");
        }
        let compact = compact_node_health(&frame);
        assert!(compact.steal_pct >= 0.0);
    }

    #[test]
    fn kmsg_degraded_clears_after_900s_while_counts_stay_cumulative() {
        let mut collector = LiveHostCollector::new();
        let ev = KmsgEvent {
            kind: podstat_schema::telemetry::KmsgKind::HrtimerStall,
            severity: 3,
            seq: 1,
            ts_unix_s: 1_700_000_000,
            duration_ns: Some(2_500_000),
            message: "hrtimer: interrupt took 2500000 ns".to_string(),
        };
        collector.ingest_kmsg_events(vec![ev], 1_700_000_010);
        assert_eq!(collector.kmsg_counts.get("hrtimer_stall"), Some(&1));
        assert_eq!(collector.recent_kmsg.len(), 1);

        // Exactly at 900 seconds: event stays active.
        collector.ingest_kmsg_events(Vec::new(), 1_700_000_900);
        assert_eq!(collector.recent_kmsg.len(), 1);

        // Past 900 seconds: event prunes and degraded clears, counts remain cumulative.
        let mut collectors = BTreeMap::new();
        let health = collector.collect_kmsg_tick(1_700_000_901, &mut collectors);
        assert!(!health.degraded);
        assert!(health.recent_events.is_empty());
        assert_eq!(health.counts.get("hrtimer_stall"), Some(&1));
    }
}
