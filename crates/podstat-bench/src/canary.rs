// SPDX-License-Identifier: 0BSD
//! Idle-gated micro-canary runner, baseline comparison, and benchmark orchestration.

use crate::cpu_probe::{
    CpuProbeConfig, REGIME_HEALTHY, classify_regime_with_threshold, run_multi_thread_probe, run_single_thread_probe,
};
use crate::fsync_probe::{FsyncProbeConfig, run_fsync_probe};
use crate::mem_probe::{MemProbeConfig, run_mem_probe};
use crate::stats::now_unix_ms;
use podstat_schema::SCHEMA_BENCH_V1;
use podstat_schema::bench::{BenchReportV1, CanaryComparison, CanarySummary};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MICRO_CANARY_MIN_REM_MS: u64 = 15;
const MICRO_CANARY_MEM_BYTES: usize = 4 * 1024 * 1024;

/// Execution profile for `run_bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchMode {
    MicroCanary,
    Quick,
    Full,
}

impl BenchMode {
    /// Returns the wire-format name of the benchmark mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MicroCanary => "micro_canary",
            Self::Quick => "quick",
            Self::Full => "full",
        }
    }
}

/// Options controlling which probes execute and their wall-time cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchOptions {
    pub mode: BenchMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<PathBuf>,
    pub include_mem: bool,
    pub include_fsync: bool,
    pub include_multi: bool,
    pub max_wall_ms: u64,
}

impl BenchOptions {
    /// Low-duty-cycle micro-canary options with a 50 ms hard wall-time cap.
    pub fn micro_canary() -> Self {
        Self {
            mode: BenchMode::MicroCanary,
            scratch_dir: None,
            include_mem: true,
            include_fsync: true,
            include_multi: false,
            max_wall_ms: 50,
        }
    }

    /// Interactive quick benchmark options (`podstat bench --quick`).
    pub fn quick() -> Self {
        Self {
            mode: BenchMode::Quick,
            scratch_dir: None,
            include_mem: true,
            include_fsync: true,
            include_multi: true,
            max_wall_ms: 2_000,
        }
    }

    /// Full benchmark options (`podstat bench`).
    pub fn full() -> Self {
        Self {
            mode: BenchMode::Full,
            scratch_dir: None,
            include_mem: true,
            include_fsync: true,
            include_multi: true,
            max_wall_ms: 10_000,
        }
    }
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self::micro_canary()
    }
}

/// Stored healthy node baseline used to detect noisy-neighbor degradation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanaryBaseline {
    pub ops_per_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_p50_ns: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fsync_p50_ms: Option<f64>,
}

impl CanaryBaseline {
    /// Builds a baseline record from an existing benchmark report.
    pub fn from_report(report: &BenchReportV1) -> Self {
        Self {
            ops_per_sec: report.cpu_single.ops_per_sec,
            mem_p50_ns: report.memory.as_ref().map(|m| m.p50_ns),
            fsync_p50_ms: report.fsync.as_ref().map(|f| f.p50_ms),
        }
    }
}

/// Configuration for the periodic idle-gated canary and drift thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdleCanaryConfig {
    pub enabled: bool,
    pub interval_s: u64,
    pub max_host_cpu_pct: f64,
    pub max_wall_ms: u64,
    pub min_canary_ratio: f64,
    pub max_mem_ratio: f64,
    pub max_mem_spread: f64,
    pub max_fsync_ratio: f64,
}

impl Default for IdleCanaryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_s: 1_800,
            max_host_cpu_pct: 20.0,
            max_wall_ms: 50,
            min_canary_ratio: 0.70,
            max_mem_ratio: 2.0,
            max_mem_spread: 2.5,
            max_fsync_ratio: 3.0,
        }
    }
}

/// Scheduler gate that allows micro-canaries only when enabled, due, and idle.
#[derive(Debug, Clone)]
pub struct IdleCanaryGate {
    cfg: IdleCanaryConfig,
    last_run_s: Option<i64>,
    last_run_mono: Option<Instant>,
}

impl IdleCanaryGate {
    /// Creates a new gate with no prior run recorded.
    pub fn new(cfg: IdleCanaryConfig) -> Self {
        Self { cfg, last_run_s: None, last_run_mono: None }
    }

    /// Returns the gate configuration.
    pub fn config(&self) -> &IdleCanaryConfig {
        &self.cfg
    }

    /// Returns the timestamp of the last recorded canary run, if any.
    pub fn last_run_s(&self) -> Option<i64> {
        self.last_run_s
    }

    /// Returns `true` only when enabled, interval elapsed, and host CPU is below threshold.
    pub fn should_run(&self, now_s: i64, host_cpu_pct: f64) -> bool {
        self.should_run_at(now_s, Instant::now(), host_cpu_pct)
    }

    fn should_run_at(&self, now_s: i64, now_mono: Instant, host_cpu_pct: f64) -> bool {
        if !self.cfg.enabled {
            return false;
        }
        if !host_cpu_pct.is_finite() || host_cpu_pct >= self.cfg.max_host_cpu_pct {
            return false;
        }
        if self.last_run_s.is_none() && self.last_run_mono.is_none() {
            return true;
        }
        let interval = Duration::from_secs(self.cfg.interval_s);
        let mono_due = self.last_run_mono.is_some_and(|prev| now_mono.saturating_duration_since(prev) >= interval);
        let wall_due = self.last_run_s.is_some_and(|prev| {
            let elapsed = now_s.saturating_sub(prev);
            elapsed >= 0 && (elapsed as u64) >= self.cfg.interval_s
        });
        mono_due || wall_due
    }

    /// Records the Unix second timestamp of a completed canary execution.
    pub fn record_run(&mut self, now_s: i64) {
        self.record_run_at(now_s, Instant::now());
    }

    fn record_run_at(&mut self, now_s: i64, now_mono: Instant) {
        self.last_run_s = Some(now_s);
        self.last_run_mono = Some(now_mono);
    }
}

/// Evaluates a benchmark report against a stored baseline and drift thresholds.
pub fn compare_against_baseline(
    report: &BenchReportV1,
    baseline: &CanaryBaseline,
    cfg: &IdleCanaryConfig,
) -> CanaryComparison {
    let canary_ratio = if baseline.ops_per_sec.is_finite() && baseline.ops_per_sec > 0.0 {
        report.cpu_single.ops_per_sec / baseline.ops_per_sec
    } else {
        1.0
    };

    let mut reasons = Vec::new();
    let effective_regime = classify_regime_with_threshold(
        report.cpu_single.cpu_wall_ratio,
        report.cpu_single.sched_wait_ms,
        report.cpu_single.wall_ms,
        Some(canary_ratio),
        cfg.min_canary_ratio,
    );

    if baseline.ops_per_sec > 0.0 && canary_ratio < cfg.min_canary_ratio {
        reasons.push(format!("cpu ratio {canary_ratio:.2} below {:.2} ({effective_regime})", cfg.min_canary_ratio));
    } else if effective_regime != REGIME_HEALTHY {
        reasons.push(format!(
            "cpu preemption regime {effective_regime} (cpu_wall_ratio {:.2})",
            report.cpu_single.cpu_wall_ratio
        ));
    }

    let mem_ratio = match (&report.memory, baseline.mem_p50_ns) {
        (Some(mem), Some(base_ns)) if base_ns.is_finite() && base_ns > 0.0 => Some(mem.p50_ns / base_ns),
        _ => None,
    };
    if let Some(ratio) = mem_ratio
        && ratio > cfg.max_mem_ratio
    {
        reasons.push(format!("memory p50 ratio {ratio:.2} exceeds {:.2}", cfg.max_mem_ratio));
    }
    if let Some(mem) = &report.memory
        && mem.spread_p95_p50 > cfg.max_mem_spread
    {
        reasons.push(format!("memory p95/p50 spread {:.2} exceeds {:.2}", mem.spread_p95_p50, cfg.max_mem_spread));
    }

    let fsync_ratio = match (&report.fsync, baseline.fsync_p50_ms) {
        (Some(fsync), Some(base_ms)) if base_ms.is_finite() && base_ms > 0.0 => Some(fsync.p50_ms / base_ms),
        _ => None,
    };
    if let Some(ratio) = fsync_ratio
        && ratio > cfg.max_fsync_ratio
    {
        reasons.push(format!("fsync p50 ratio {ratio:.2} exceeds {:.2}", cfg.max_fsync_ratio));
    }

    CanaryComparison {
        baseline_ops_per_sec: baseline.ops_per_sec,
        canary_ratio,
        baseline_mem_p50_ns: baseline.mem_p50_ns,
        mem_ratio,
        baseline_fsync_p50_ms: baseline.fsync_p50_ms,
        fsync_ratio,
        degraded: !reasons.is_empty(),
        reasons,
    }
}

/// Converts a full benchmark report into a compact `CanarySummary` for frames and heartbeats.
pub fn to_summary(report: &BenchReportV1) -> CanarySummary {
    let canary_ratio = report.baseline_comparison.as_ref().map_or(1.0, |c| c.canary_ratio);
    let degraded =
        report.baseline_comparison.as_ref().map_or(report.cpu_single.regime != REGIME_HEALTHY, |c| c.degraded);

    CanarySummary {
        ts_ms: report.ts_ms,
        ops_per_sec: report.cpu_single.ops_per_sec,
        canary_ratio,
        cpu_wall_ratio: report.cpu_single.cpu_wall_ratio,
        regime: report.cpu_single.regime.clone(),
        mem_p50_ns: report.memory.as_ref().map(|m| m.p50_ns),
        mem_spread: report.memory.as_ref().map(|m| m.spread_p95_p50),
        fsync_p50_ms: report.fsync.as_ref().map(|f| f.p50_ms),
        degraded,
    }
}

fn remaining_ms(start: Instant, budget_ms: u64) -> u64 {
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    budget_ms.saturating_sub(elapsed_ms)
}

/// Executes the configured benchmark probes and optional baseline drift comparison.
pub fn run_bench(opts: &BenchOptions, baseline: Option<&CanaryBaseline>, cfg: &IdleCanaryConfig) -> BenchReportV1 {
    let bench_start = Instant::now();
    let total_budget_ms = if opts.max_wall_ms > 0 {
        opts.max_wall_ms
    } else {
        match opts.mode {
            BenchMode::MicroCanary => cfg.max_wall_ms.max(1),
            BenchMode::Quick => 2_000,
            BenchMode::Full => 10_000,
        }
    };

    let cpu_cfg = match opts.mode {
        BenchMode::MicroCanary => {
            let cap = if opts.include_mem || opts.include_fsync {
                (total_budget_ms / 3).clamp(4, 15).min(total_budget_ms)
            } else {
                total_budget_ms
            };
            CpuProbeConfig::micro_canary(cap)
        }
        BenchMode::Quick => CpuProbeConfig::quick(),
        BenchMode::Full => CpuProbeConfig::full(),
    };

    let mut cpu_single = run_single_thread_probe(&cpu_cfg, baseline.map(|b| b.ops_per_sec));
    if let Some(base) = baseline
        && base.ops_per_sec.is_finite()
        && base.ops_per_sec > 0.0
    {
        let ratio = cpu_single.ops_per_sec / base.ops_per_sec;
        cpu_single.regime = classify_regime_with_threshold(
            cpu_single.cpu_wall_ratio,
            cpu_single.sched_wait_ms,
            cpu_single.wall_ms,
            Some(ratio),
            cfg.min_canary_ratio,
        )
        .to_string();
    }

    let cpu_multi = if opts.include_multi {
        let threads = std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX));
        let iters = match opts.mode {
            BenchMode::MicroCanary => 65_536,
            BenchMode::Quick => 500_000,
            BenchMode::Full => 2_000_000,
        };
        Some(run_multi_thread_probe(threads, iters, cpu_single.ops_per_sec))
    } else {
        None
    };

    let memory = if opts.include_mem {
        let rem = remaining_ms(bench_start, total_budget_ms);
        match opts.mode {
            BenchMode::MicroCanary if rem < MICRO_CANARY_MIN_REM_MS => None,
            BenchMode::MicroCanary => {
                let mut mem_cfg = MemProbeConfig::micro_canary();
                mem_cfg.working_set_bytes = MICRO_CANARY_MEM_BYTES;
                mem_cfg.max_wall_ms = if opts.include_fsync { (rem / 2).min(15) } else { rem.min(15) };
                Some(run_mem_probe(&mem_cfg))
            }
            BenchMode::Quick => Some(run_mem_probe(&MemProbeConfig::quick())),
            BenchMode::Full => Some(run_mem_probe(&MemProbeConfig::full())),
        }
    } else {
        None
    };

    let fsync = if opts.include_fsync {
        let rem = remaining_ms(bench_start, total_budget_ms);
        let fsync_cfg = match opts.mode {
            BenchMode::MicroCanary if rem < MICRO_CANARY_MIN_REM_MS => None,
            BenchMode::MicroCanary => Some(FsyncProbeConfig::micro_canary(opts.scratch_dir.clone(), rem.min(15))),
            BenchMode::Quick => Some(FsyncProbeConfig::quick(opts.scratch_dir.clone())),
            BenchMode::Full => Some(FsyncProbeConfig::full(opts.scratch_dir.clone())),
        };
        fsync_cfg.and_then(|fc| run_fsync_probe(&fc).ok())
    } else {
        None
    };

    let mut report = BenchReportV1 {
        schema: SCHEMA_BENCH_V1.to_string(),
        ts_ms: now_unix_ms(),
        mode: opts.mode.as_str().to_string(),
        cpu_single,
        cpu_multi,
        memory,
        fsync,
        baseline_comparison: None,
    };

    if let Some(base) = baseline {
        report.baseline_comparison = Some(compare_against_baseline(&report, base, cfg));
    }

    report
}

#[cfg(test)]
#[path = "canary_tests.rs"]
mod tests;
