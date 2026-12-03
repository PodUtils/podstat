// SPDX-License-Identifier: 0BSD
//! Heartbeat, dual-clock evaluation, outside prober, alert, and rollup schemas.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Compact host health summary carried in `podstat daemon` heartbeats (`GitHub #3`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompactNodeHealth {
    pub steal_pct: f64,
    pub psi_cpu_some_10: f64,
    pub run_delay_ms_per_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canary_ratio: Option<f64>,
    pub kmsg_errors: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_min_avail_pct: Option<f64>,
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_alerts: Vec<String>,
}

/// Unified heartbeat payload carrying `#1` progress ages and `#3` node health.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatV1 {
    pub schema: String,
    pub node: String,
    pub seq: u64,
    pub sent_at_s: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<BTreeMap<String, u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<CompactNodeHealth>,
}

/// Single stalled progress subsystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StalledKey {
    pub key: String,
    pub age_s: u64,
    pub threshold_s: u64,
}

/// Dual-clock state verdict (`Silent` takes precedence over `Stalled`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DualClockVerdict {
    Ok,
    Stalled { key: String, age_s: u64, threshold_s: u64 },
    Silent { silent_s: u64, dead_after_s: u64 },
}

/// Full dual-clock evaluation output for one node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeEvalReport {
    pub node: String,
    pub verdict: DualClockVerdict,
    pub progress_unknown: bool,
    pub silent_s: u64,
    pub dead_after_s: u64,
    pub rtt_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stalled_keys: Vec<StalledKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canary_ok: Option<bool>,
}

/// Alert severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    Warn,
    Critical,
}

/// Persisted open/closed alert state for open-once and close-on-recovery hysteresis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertState {
    pub key: String,
    pub severity: AlertSeverity,
    pub active: bool,
    pub consecutive_failures: u32,
    #[serde(default)]
    pub consecutive_ok: u32,
    pub opened_at_s: Option<i64>,
    pub last_change_s: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
}

/// Alert transition event sent to sinks (webhook, GitHub issue, SMTP).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertTransition {
    pub key: String,
    pub opened: bool,
    pub severity: AlertSeverity,
    pub ts_s: i64,
    pub summary: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
}

/// Outcome of probing one target from one vantage point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetProbeResult {
    pub target: String,
    pub kind: String,
    pub vantage: String,
    pub ok: bool,
    pub rtt_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub ts_s: i64,
}

/// Reported disagreement when two or more vantage points observe different reachability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VantageDisagreement {
    pub target: String,
    pub ok_vantages: Vec<String>,
    pub failed_vantages: Vec<String>,
}

/// Output of `podstat run --config FILE --state FILE --json` (`podstat.probe.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeReportV1 {
    pub schema: String,
    pub vantage: String,
    pub ts_s: i64,
    pub probes: Vec<TargetProbeResult>,
    pub heartbeats: Vec<NodeEvalReport>,
    pub disagreements: Vec<VantageDisagreement>,
    pub transitions: Vec<AlertTransition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sink_errors: Vec<String>,
    pub ok: bool,
}

/// Persisted network rollup row (`5m`, `hour`, `day`, `month`, `year`, `top`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetRollupRow {
    pub iface: String,
    pub ts_s: i64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_p95_bps: u64,
    pub tx_p95_bps: u64,
    pub rx_max_bps: u64,
    pub tx_max_bps: u64,
}

/// Persisted metric rollup row with averages and tail quantiles (`p50`/`p95`/`p99`/`max`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricRollupRow {
    pub series: String,
    pub ts_s: i64,
    pub count: u64,
    pub mean: f64,
    pub min: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}
