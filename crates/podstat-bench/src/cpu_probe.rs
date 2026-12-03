// SPDX-License-Identifier: 0BSD
//! Deterministic single-thread IPC and multi-thread scaling compute probes.

use crate::stats::ThreadClockStart;
use podstat_schema::bench::{MultiThreadProbe, SingleThreadProbe};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

/// Default deterministic seed for the single-thread integer workload.
pub const DEFAULT_CPU_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// Diagnostic regime when compute throughput and CPU residency are healthy.
pub const REGIME_HEALTHY: &str = "healthy";

/// Diagnostic regime when guest CFS runqueue delay explains off-CPU time.
pub const REGIME_GUEST_CFS_PREEMPTION: &str = "guest_cfs_preemption";

/// Diagnostic regime when hidden host vCPU preemption or IRQ steals wall time.
pub const REGIME_HOST_VCPU_PREEMPTION: &str = "host_vcpu_preemption";

/// Diagnostic regime when CPU residency is high yet throughput drops vs baseline.
pub const REGIME_IPC_OR_CLOCK_THROTTLING: &str = "ipc_or_clock_throttling";

/// Minimum `thread_cpu_ms / wall_ms` ratio required to treat CPU residency as healthy.
pub const DEFAULT_CPU_WALL_RATIO_THRESHOLD: f64 = 0.85;

/// Minimum `current_ops / baseline_ops` ratio before flagging IPC or clock throttling.
pub const DEFAULT_BASELINE_RATIO_THRESHOLD: f64 = 0.70;

const XORSHIFT_MULT: u64 = 0x2545_f491_4f6c_dd1d;
const BRANCH_ADD_EVEN: u64 = 0x94d0_49bb_1331_11eb;
const BRANCH_MUL_ODD: u64 = 0xbf58_476d_1ce4_e5b9;
const WARMUP_CHUNK_ITERS: u64 = 16_384;

/// Configuration for `run_single_thread_probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuProbeConfig {
    pub seed: u64,
    pub target_iterations: u64,
    pub chunk_iterations: u64,
    pub max_wall_ms: u64,
    pub warmup_ms: u64,
}

impl CpuProbeConfig {
    /// Low-duty-cycle configuration for periodic idle micro-canaries.
    pub const fn micro_canary(max_wall_ms: u64) -> Self {
        Self {
            seed: DEFAULT_CPU_SEED,
            target_iterations: 2_000_000,
            chunk_iterations: 32_768,
            max_wall_ms,
            warmup_ms: 1,
        }
    }

    /// Interactive quick benchmark configuration.
    pub const fn quick() -> Self {
        Self {
            seed: DEFAULT_CPU_SEED,
            target_iterations: 10_000_000,
            chunk_iterations: 65_536,
            max_wall_ms: 500,
            warmup_ms: 2,
        }
    }

    /// Extended benchmark configuration.
    pub const fn full() -> Self {
        Self {
            seed: DEFAULT_CPU_SEED,
            target_iterations: 40_000_000,
            chunk_iterations: 65_536,
            max_wall_ms: 2_000,
            warmup_ms: 4,
        }
    }
}

impl Default for CpuProbeConfig {
    fn default() -> Self {
        Self::micro_canary(15)
    }
}

/// Runs a serial, data-dependent integer and branch recurrence.
///
/// Combines Xorshift64*, bit rotations, wrapping multiplication, and a
/// data-dependent branch so LLVM cannot fold or vectorize the loop.
#[inline(never)]
pub fn run_cpu_kernel(seed: u64, iterations: u64) -> u64 {
    let mut x = core::hint::black_box(seed);
    for _ in 0..iterations {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        x = x.wrapping_mul(XORSHIFT_MULT);
        if (x & 1) == 0 {
            x = x.rotate_left(17).wrapping_add(BRANCH_ADD_EVEN);
        } else {
            x = x.rotate_left(29).wrapping_mul(BRANCH_MUL_ODD);
        }
    }
    core::hint::black_box(x)
}

/// Classifies the single-thread probe into one of four diagnostic regimes.
pub fn classify_regime(
    cpu_wall_ratio: f64,
    sched_wait_ms: f64,
    wall_ms: f64,
    baseline_ratio: Option<f64>,
) -> &'static str {
    classify_regime_with_threshold(
        cpu_wall_ratio,
        sched_wait_ms,
        wall_ms,
        baseline_ratio,
        DEFAULT_BASELINE_RATIO_THRESHOLD,
    )
}

/// Classifies the single-thread probe using a custom baseline ratio threshold.
pub fn classify_regime_with_threshold(
    cpu_wall_ratio: f64,
    sched_wait_ms: f64,
    wall_ms: f64,
    baseline_ratio: Option<f64>,
    min_baseline_ratio: f64,
) -> &'static str {
    let ratio = if cpu_wall_ratio.is_finite() { cpu_wall_ratio.clamp(0.0, 1.0) } else { 1.0 };
    let wait_ms = if sched_wait_ms.is_finite() { sched_wait_ms.max(0.0) } else { 0.0 };
    let total_ms = if wall_ms.is_finite() { wall_ms.max(0.0) } else { 0.0 };

    if ratio < DEFAULT_CPU_WALL_RATIO_THRESHOLD {
        let missing_ms = (total_ms * (1.0 - ratio)).max(0.0);
        if missing_ms > 0.0 && wait_ms >= 0.5 * missing_ms {
            REGIME_GUEST_CFS_PREEMPTION
        } else {
            REGIME_HOST_VCPU_PREEMPTION
        }
    } else if let Some(base_ratio) = baseline_ratio
        && base_ratio.is_finite()
        && base_ratio < min_baseline_ratio
    {
        REGIME_IPC_OR_CLOCK_THROTTLING
    } else {
        REGIME_HEALTHY
    }
}

/// Runs a warm-up pass so kernel thread CPU accounting (`rq->clock_task`) starts non-zero.
fn run_warmup(seed: u64, warmup_ms: u64, max_wall_ms: u64) {
    if warmup_ms == 0 {
        return;
    }
    let effective_ms = if max_wall_ms > 0 { warmup_ms.min((max_wall_ms / 4).max(1)) } else { warmup_ms };
    let limit = Duration::from_millis(effective_ms);
    let start = Instant::now();
    let mut state = seed ^ 0x5555_aaaa_5555_aaaa;
    while start.elapsed() < limit {
        state = run_cpu_kernel(state, WARMUP_CHUNK_ITERS);
    }
    let _ = core::hint::black_box(state);
}

/// Executes the single-thread compute/IPC probe and classifies its regime.
pub fn run_single_thread_probe(cfg: &CpuProbeConfig, baseline_ops_per_sec: Option<f64>) -> SingleThreadProbe {
    let probe_start = Instant::now();
    let total_budget = if cfg.max_wall_ms > 0 { Some(Duration::from_millis(cfg.max_wall_ms)) } else { None };

    run_warmup(cfg.seed, cfg.warmup_ms, cfg.max_wall_ms);

    let target = cfg.target_iterations.max(1);
    let chunk = cfg.chunk_iterations.max(1).min(target);
    let clock = ThreadClockStart::capture();

    let mut executed: u64 = 0;
    let mut checksum = cfg.seed;

    while executed < target {
        let step = (target - executed).min(chunk);
        checksum = run_cpu_kernel(checksum, step);
        executed += step;

        if let Some(limit) = total_budget
            && probe_start.elapsed() >= limit
        {
            break;
        }
    }

    let delta = clock.elapsed();
    let wall_ms = delta.wall_ms.max(1e-6);
    let thread_cpu_ms = delta.thread_cpu_ms.max(0.0);
    let cpu_wall_ratio = (thread_cpu_ms / wall_ms).clamp(0.0, 1.0);
    let sched_wait_ms = delta.sched_wait_ms.max(0.0);
    let ops_per_sec = (executed as f64) / (wall_ms / 1_000.0);
    let baseline_ratio = baseline_ops_per_sec.filter(|b| b.is_finite() && *b > 0.0).map(|b| ops_per_sec / b);
    let regime = classify_regime(cpu_wall_ratio, sched_wait_ms, wall_ms, baseline_ratio).to_string();

    SingleThreadProbe { ops_per_sec, wall_ms, thread_cpu_ms, cpu_wall_ratio, sched_wait_ms, regime, checksum }
}

/// Executes the deterministic workload across `threads` synchronized worker threads.
///
/// Computes `scaling_ratio = aggregate_ops_per_sec / (single_ops * threads as f64)`.
pub fn run_multi_thread_probe(threads: u32, iters_per_thread: u64, single_ops: f64) -> MultiThreadProbe {
    let thread_count = threads.max(1);
    let iters = iters_per_thread.max(1);
    let start_barrier = Arc::new(Barrier::new((thread_count as usize) + 1));
    let mut handles = Vec::with_capacity(thread_count as usize);

    for idx in 0..thread_count {
        let barrier = Arc::clone(&start_barrier);
        let seed = DEFAULT_CPU_SEED.wrapping_add(u64::from(idx) + 1);
        handles.push(thread::spawn(move || {
            barrier.wait();
            run_cpu_kernel(seed, iters)
        }));
    }

    start_barrier.wait();
    let t0 = Instant::now();
    let mut sink: u64 = 0;
    for handle in handles {
        if let Ok(val) = handle.join() {
            sink ^= val;
        }
    }
    let _ = core::hint::black_box(sink);

    let elapsed_s = t0.elapsed().as_secs_f64().max(1e-9);
    let total_ops = f64::from(thread_count) * (iters as f64);
    let aggregate_ops_per_sec = total_ops / elapsed_s;
    let ideal_ops = single_ops * f64::from(thread_count);
    let scaling_ratio = if ideal_ops.is_finite() && ideal_ops > 0.0 { aggregate_ops_per_sec / ideal_ops } else { 0.0 };

    MultiThreadProbe { threads: thread_count, aggregate_ops_per_sec, scaling_ratio }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_kernel_is_deterministic_and_composable() {
        let full = run_cpu_kernel(DEFAULT_CPU_SEED, 20_000);
        let repeated = run_cpu_kernel(DEFAULT_CPU_SEED, 20_000);
        assert_eq!(full, repeated);

        let part1 = run_cpu_kernel(DEFAULT_CPU_SEED, 7_500);
        let part2 = run_cpu_kernel(part1, 12_500);
        assert_eq!(full, part2);
    }

    #[test]
    fn four_regime_diagnostic_matrix() {
        struct Case {
            name: &'static str,
            cpu_wall_ratio: f64,
            sched_wait_ms: f64,
            wall_ms: f64,
            baseline_ratio: Option<f64>,
            expected: &'static str,
        }

        let cases = [
            Case {
                name: "healthy without baseline",
                cpu_wall_ratio: 0.98,
                sched_wait_ms: 0.1,
                wall_ms: 10.0,
                baseline_ratio: None,
                expected: REGIME_HEALTHY,
            },
            Case {
                name: "healthy at 0.70 baseline",
                cpu_wall_ratio: 0.95,
                sched_wait_ms: 0.2,
                wall_ms: 10.0,
                baseline_ratio: Some(0.70),
                expected: REGIME_HEALTHY,
            },
            Case {
                name: "guest cfs preemption when run_delay explains gap",
                cpu_wall_ratio: 0.50,
                sched_wait_ms: 8.0,
                wall_ms: 20.0,
                baseline_ratio: Some(0.45),
                expected: REGIME_GUEST_CFS_PREEMPTION,
            },
            Case {
                name: "host vcpu preemption when run_delay is tiny",
                cpu_wall_ratio: 0.40,
                sched_wait_ms: 0.2,
                wall_ms: 20.0,
                baseline_ratio: Some(0.35),
                expected: REGIME_HOST_VCPU_PREEMPTION,
            },
            Case {
                name: "ipc or clock throttling at 0.99 cpu_wall_ratio and 0 pct steal",
                cpu_wall_ratio: 0.99,
                sched_wait_ms: 0.0,
                wall_ms: 15.0,
                baseline_ratio: Some(0.20),
                expected: REGIME_IPC_OR_CLOCK_THROTTLING,
            },
        ];

        for case in cases {
            let got = classify_regime(case.cpu_wall_ratio, case.sched_wait_ms, case.wall_ms, case.baseline_ratio);
            assert_eq!(got, case.expected, "case: {}", case.name);
        }
    }

    #[test]
    fn single_and_multi_thread_probes_produce_valid_metrics() {
        let cfg = CpuProbeConfig {
            seed: DEFAULT_CPU_SEED,
            target_iterations: 200_000,
            chunk_iterations: 32_768,
            max_wall_ms: 50,
            warmup_ms: 1,
        };
        let single = run_single_thread_probe(&cfg, None);
        assert!(single.ops_per_sec > 0.0);
        assert!(single.wall_ms > 0.0);
        assert!((0.0..=1.0).contains(&single.cpu_wall_ratio));
        assert!(matches!(
            single.regime.as_str(),
            REGIME_HEALTHY | REGIME_GUEST_CFS_PREEMPTION | REGIME_HOST_VCPU_PREEMPTION
        ));

        let multi = run_multi_thread_probe(2, 50_000, single.ops_per_sec);
        assert_eq!(multi.threads, 2);
        assert!(multi.aggregate_ops_per_sec > 0.0);
        assert!(multi.scaling_ratio > 0.0);
    }
}
