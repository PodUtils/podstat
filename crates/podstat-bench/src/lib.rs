// SPDX-License-Identifier: 0BSD
//! Deterministic noisy-neighbor IPC, memory-latency, and fsync micro-canaries.

pub mod canary;
pub mod cpu_probe;
pub mod fsync_probe;
pub mod mem_probe;
mod stats;

pub use canary::{
    BenchMode, BenchOptions, CanaryBaseline, IdleCanaryConfig, IdleCanaryGate, compare_against_baseline, run_bench,
    to_summary,
};
pub use cpu_probe::{
    CpuProbeConfig, DEFAULT_BASELINE_RATIO_THRESHOLD, DEFAULT_CPU_SEED, DEFAULT_CPU_WALL_RATIO_THRESHOLD,
    REGIME_GUEST_CFS_PREEMPTION, REGIME_HEALTHY, REGIME_HOST_VCPU_PREEMPTION, REGIME_IPC_OR_CLOCK_THROTTLING,
    classify_regime, classify_regime_with_threshold, run_cpu_kernel, run_multi_thread_probe, run_single_thread_probe,
};
pub use fsync_probe::{
    FSYNC_BLOCK_BYTES, FsyncProbeConfig, RAMFS_MAGIC, TMPFS_MAGIC, TMPFS_WARNING, resolve_scratch_dir, run_fsync_probe,
    warning_for_fs_magic,
};
pub use mem_probe::{
    CACHE_LINE_BYTES, CacheNode, DEFAULT_MEM_SEED, MemProbeConfig, ThpPreference, build_sattolo_cycle, run_mem_probe,
};
pub use podstat_schema as schema;
