// SPDX-License-Identifier: 0BSD
//! Unit tests for canary gating, baseline drift comparison, and budget caps.

use super::*;
use crate::cpu_probe::{REGIME_IPC_OR_CLOCK_THROTTLING, classify_regime};
use podstat_schema::bench::{FsyncProbe, MemLatencyProbe, SingleThreadProbe};

fn sample_report(
    ops_per_sec: f64,
    cpu_wall_ratio: f64,
    mem_p50_ns: f64,
    spread: f64,
    fsync_p50_ms: f64,
) -> BenchReportV1 {
    BenchReportV1 {
        schema: SCHEMA_BENCH_V1.to_string(),
        ts_ms: 1_700_000_000_000,
        mode: BenchMode::MicroCanary.as_str().to_string(),
        cpu_single: SingleThreadProbe {
            ops_per_sec,
            wall_ms: 10.0,
            thread_cpu_ms: 10.0 * cpu_wall_ratio,
            cpu_wall_ratio,
            sched_wait_ms: 0.0,
            regime: classify_regime(cpu_wall_ratio, 0.0, 10.0, None).to_string(),
            checksum: 0xdead_beef,
        },
        cpu_multi: None,
        memory: Some(MemLatencyProbe {
            working_set_bytes: 16 * 1024 * 1024,
            stride_bytes: 64,
            hops: 80_000,
            thp_mode: "default".to_string(),
            p50_ns: mem_p50_ns,
            p95_ns: mem_p50_ns * spread,
            p99_ns: mem_p50_ns * spread * 1.1,
            max_ns: mem_p50_ns * spread * 1.2,
            spread_p95_p50: spread,
        }),
        fsync: Some(FsyncProbe {
            path: "/var/tmp".to_string(),
            block_bytes: 4096,
            samples: 5,
            direct_io: true,
            fs_warning: None,
            p50_ms: fsync_p50_ms,
            p95_ms: fsync_p50_ms * 1.5,
            max_ms: fsync_p50_ms * 2.0,
        }),
        baseline_comparison: None,
    }
}

#[test]
fn idle_canary_gate_enforces_enabled_cpu_and_interval() {
    let mut cfg = IdleCanaryConfig::default();
    assert!(!cfg.enabled);
    let gate_disabled = IdleCanaryGate::new(cfg.clone());
    assert!(!gate_disabled.should_run(10_000, 5.0));

    cfg.enabled = true;
    cfg.interval_s = 1_800;
    cfg.max_host_cpu_pct = 20.0;
    let mut gate = IdleCanaryGate::new(cfg);

    assert!(!gate.should_run(10_000, 20.0));
    assert!(!gate.should_run(10_000, 35.0));
    assert!(!gate.should_run(10_000, f64::NAN));
    assert!(gate.should_run(10_000, 19.9));

    gate.record_run(10_000);
    assert_eq!(gate.last_run_s(), Some(10_000));
    assert!(!gate.should_run(10_900, 5.0));
    assert!(!gate.should_run(11_799, 5.0));
    assert!(gate.should_run(11_800, 5.0));
    assert!(!gate.should_run(11_800, 25.0));

    // Backwards NTP wall-clock jump must not freeze periodic canaries.
    let t0 = Instant::now();
    gate.record_run_at(100_000, t0);
    assert!(!gate.should_run_at(64_000, t0 + Duration::from_secs(1_799), 5.0));
    assert!(gate.should_run_at(65_800, t0 + Duration::from_secs(1_800), 5.0));
}

#[test]
fn baseline_comparison_flags_hidden_ipc_throttling_at_zero_steal() {
    let cfg = IdleCanaryConfig::default();
    let healthy = sample_report(100_000_000.0, 0.99, 60.0, 1.2, 1.0);
    let baseline = CanaryBaseline::from_report(&healthy);

    let healthy_cmp = compare_against_baseline(&healthy, &baseline, &cfg);
    assert!(!healthy_cmp.degraded);
    assert!(healthy_cmp.reasons.is_empty());

    let mut throttled = sample_report(20_000_000.0, 0.99, 150.0, 3.0, 4.5);
    throttled.cpu_single.regime = REGIME_IPC_OR_CLOCK_THROTTLING.to_string();
    let cmp = compare_against_baseline(&throttled, &baseline, &cfg);
    assert!(cmp.degraded);
    assert!((cmp.canary_ratio - 0.20).abs() < 1e-6);
    assert!(cmp.reasons.iter().any(|r| r.contains(REGIME_IPC_OR_CLOCK_THROTTLING)));
    assert!(cmp.reasons.iter().any(|r| r.contains("memory p50 ratio")));
    assert!(cmp.reasons.iter().any(|r| r.contains("memory p95/p50 spread")));
    assert!(cmp.reasons.iter().any(|r| r.contains("fsync p50 ratio")));

    throttled.baseline_comparison = Some(cmp);
    let summary = to_summary(&throttled);
    assert!(summary.degraded);
    assert_eq!(summary.regime, REGIME_IPC_OR_CLOCK_THROTTLING);
    assert!((summary.canary_ratio - 0.20).abs() < 1e-6);
    assert_eq!(summary.mem_p50_ns, Some(150.0));
    assert_eq!(summary.mem_spread, Some(3.0));
    assert_eq!(summary.fsync_p50_ms, Some(4.5));
}

#[test]
fn micro_canary_respects_50ms_budget() {
    let opts = BenchOptions {
        mode: BenchMode::MicroCanary,
        scratch_dir: None,
        include_mem: false,
        include_fsync: false,
        include_multi: false,
        max_wall_ms: 15,
    };
    let cfg = IdleCanaryConfig::default();
    let start = Instant::now();
    let report = run_bench(&opts, None, &cfg);
    let elapsed = start.elapsed();

    assert_eq!(report.schema, SCHEMA_BENCH_V1);
    assert_eq!(report.mode, "micro_canary");
    assert!(report.cpu_single.ops_per_sec > 0.0);
    assert!(elapsed <= Duration::from_millis(50), "micro-canary exceeded 50 ms budget: {elapsed:?}");

    let json = serde_json::to_string(&report).expect("serialize report");
    let parsed: BenchReportV1 = serde_json::from_str(&json).expect("deserialize report");
    assert_eq!(parsed.schema, report.schema);
    assert_eq!(parsed.ts_ms, report.ts_ms);
    assert_eq!(parsed.mode, report.mode);
    assert_eq!(parsed.cpu_single.checksum, report.cpu_single.checksum);
    assert_eq!(parsed.cpu_single.regime, report.cpu_single.regime);
    assert!((parsed.cpu_single.cpu_wall_ratio - report.cpu_single.cpu_wall_ratio).abs() < 1e-12);
    assert!((parsed.cpu_single.ops_per_sec - report.cpu_single.ops_per_sec).abs() < 1e-6);
}

#[test]
fn micro_canary_skips_mem_and_fsync_when_budget_below_15ms() {
    let opts = BenchOptions {
        mode: BenchMode::MicroCanary,
        scratch_dir: None,
        include_mem: true,
        include_fsync: true,
        include_multi: false,
        max_wall_ms: 14,
    };
    let cfg = IdleCanaryConfig::default();
    let report = run_bench(&opts, None, &cfg);
    assert!(report.memory.is_none(), "mem_probe must skip when remaining budget < 15 ms");
    assert!(report.fsync.is_none(), "fsync_probe must skip when remaining budget < 15 ms");
}
