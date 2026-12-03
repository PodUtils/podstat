// SPDX-License-Identifier: 0BSD
//! Host telemetry frame schemas for network, CPU, PSI, storage, memory, and kernel health.

use crate::CollectorStatus;
use crate::bench::CanarySummary;
use crate::prober::AlertState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Per-interface network counters and derived rates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetInterfaceSample {
    pub ifindex: u32,
    pub name: String,
    pub oper_up: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_speed_mbps: Option<u64>,
    pub mtu: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_pps: f64,
    pub tx_pps: f64,
}

/// Per-core CPU utilization breakdown in percent (0.0 to 100.0).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuCoreSample {
    pub cpu: u32,
    pub user_pct: f64,
    pub nice_pct: f64,
    pub system_pct: f64,
    pub idle_pct: f64,
    pub iowait_pct: f64,
    pub irq_pct: f64,
    pub softirq_pct: f64,
    pub steal_pct: f64,
    pub guest_pct: f64,
}

/// Aggregate CPU, steal, scheduling delay, loadavg, and cgroup throttling telemetry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuSample {
    pub user_pct: f64,
    pub nice_pct: f64,
    pub system_pct: f64,
    pub idle_pct: f64,
    pub iowait_pct: f64,
    pub irq_pct: f64,
    pub softirq_pct: f64,
    pub steal_pct: f64,
    pub guest_pct: f64,
    pub per_cpu: Vec<CpuCoreSample>,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub runnable_tasks: u32,
    pub total_tasks: u32,
    pub context_switches_per_s: f64,
    pub run_delay_ms_per_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cgroup_nr_throttled_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cgroup_throttled_us_delta: Option<u64>,
}

/// Single Linux PSI resource metric (`some` and optional `full`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PsiMetric {
    pub some_avg10: f64,
    pub some_avg60: f64,
    pub some_avg300: f64,
    pub some_total_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_avg10: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_avg60: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_avg300: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_total_us: Option<u64>,
}

/// Combined Linux Pressure Stall Information across CPU, memory, and I/O.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PsiSample {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<PsiMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<PsiMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io: Option<PsiMetric>,
}

/// Per-block-device I/O telemetry derived from `/proc/diskstats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskSample {
    pub name: String,
    pub major: u32,
    pub minor: u32,
    pub read_iops: f64,
    pub write_iops: f64,
    pub read_bps: f64,
    pub write_bps: f64,
    pub r_await_ms: f64,
    pub w_await_ms: f64,
    pub await_ms: f64,
    pub avg_queue_depth: f64,
    pub util_pct: f64,
    pub in_flight: u64,
    pub discard_iops: f64,
    pub flush_iops: f64,
}

/// Per-filesystem capacity and inode telemetry derived from `statvfs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MountSample {
    pub mountpoint: String,
    pub fs_type: String,
    pub device: String,
    pub total_bytes: u64,
    pub avail_bytes: u64,
    pub used_pct: f64,
    pub total_inodes: u64,
    pub avail_inodes: u64,
    pub is_pool: bool,
}

/// zswap pool telemetry with privilege-safe optional fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ZswapSample {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compressor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_total_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_pages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compression_ratio: Option<f64>,
    pub zswpin_delta: u64,
    pub zswpout_delta: u64,
}

/// Memory, swap, vmstat rates, and optional zswap telemetry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MemSample {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub dirty_bytes: u64,
    pub writeback_bytes: u64,
    pub slab_bytes: u64,
    pub page_tables_bytes: u64,
    pub pswpin_per_s: f64,
    pub pswpout_per_s: f64,
    pub pgmajfault_per_s: f64,
    pub oom_kill_delta: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zswap: Option<ZswapSample>,
}

/// Classification of kernel stall and error records detected in `/dev/kmsg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KmsgKind {
    SoftLockup,
    HrtimerStall,
    RcuStall,
    OomKill,
    StorageError,
}

impl KmsgKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SoftLockup => "soft_lockup",
            Self::HrtimerStall => "hrtimer_stall",
            Self::RcuStall => "rcu_stall",
            Self::OomKill => "oom_kill",
            Self::StorageError => "storage_error",
        }
    }
}

/// Matched kernel watchdog event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KmsgEvent {
    pub kind: KmsgKind,
    pub severity: u8,
    pub seq: u64,
    pub ts_unix_s: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ns: Option<u64>,
    pub message: String,
}

/// Compact host health and kernel stall summary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HealthSummary {
    pub kmsg_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kmsg_note: Option<String>,
    pub counts: BTreeMap<String, u64>,
    pub last_ts_s: BTreeMap<String, i64>,
    pub recent_events: Vec<KmsgEvent>,
    pub active_alerts: Vec<AlertState>,
    pub degraded: bool,
}

/// Complete periodic host telemetry frame (`podstat.snapshot.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryFrame {
    pub schema: String,
    pub node_id: String,
    pub seq: u64,
    pub ts_ms: i64,
    pub uptime_s: f64,
    pub collectors: BTreeMap<String, CollectorStatus>,
    pub net: Vec<NetInterfaceSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<CpuSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psi: Option<PsiSample>,
    pub disks: Vec<DiskSample>,
    pub mounts: Vec<MountSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem: Option<MemSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canary: Option<CanarySummary>,
    pub health: HealthSummary,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ext: BTreeMap<String, serde_json::Value>,
}
