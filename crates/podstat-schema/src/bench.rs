// SPDX-License-Identifier: 0BSD
//! Noisy-neighbor micro-canary and `podstat bench` schemas (`podstat.bench.v1`).

use serde::{Deserialize, Serialize};

/// Single-thread compute/IPC probe with wall-vs-thread-CPU diagnostic regime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SingleThreadProbe {
    pub ops_per_sec: f64,
    pub wall_ms: f64,
    pub thread_cpu_ms: f64,
    pub cpu_wall_ratio: f64,
    pub sched_wait_ms: f64,
    pub regime: String,
    pub checksum: u64,
}

/// Multi-thread compute scaling probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiThreadProbe {
    pub threads: u32,
    pub aggregate_ops_per_sec: f64,
    pub scaling_ratio: f64,
}

/// Working-set pointer-chasing memory-latency probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemLatencyProbe {
    pub working_set_bytes: usize,
    pub stride_bytes: usize,
    pub hops: usize,
    pub thp_mode: String,
    pub p50_ns: f64,
    pub p95_ns: f64,
    pub p99_ns: f64,
    pub max_ns: f64,
    pub spread_p95_p50: f64,
}

/// Storage 4 KiB `O_DIRECT` + `fdatasync` latency probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsyncProbe {
    pub path: String,
    pub block_bytes: usize,
    pub samples: usize,
    pub direct_io: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_warning: Option<String>,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

/// Baseline drift comparison for noisy-neighbor detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanaryComparison {
    pub baseline_ops_per_sec: f64,
    pub canary_ratio: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_mem_p50_ns: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_fsync_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fsync_ratio: Option<f64>,
    pub degraded: bool,
    pub reasons: Vec<String>,
}

/// Compact canary summary embedded in periodic telemetry frames and heartbeats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanarySummary {
    pub ts_ms: i64,
    pub ops_per_sec: f64,
    pub canary_ratio: f64,
    pub cpu_wall_ratio: f64,
    pub regime: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_p50_ns: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_spread: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fsync_p50_ms: Option<f64>,
    pub degraded: bool,
}

/// Full benchmark and canary report (`podstat.bench.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReportV1 {
    pub schema: String,
    pub ts_ms: i64,
    pub mode: String,
    pub cpu_single: SingleThreadProbe,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_multi: Option<MultiThreadProbe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemLatencyProbe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fsync: Option<FsyncProbe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_comparison: Option<CanaryComparison>,
}
