// SPDX-License-Identifier: 0BSD
//! Unit tests for CPU, schedstat, loadavg, PSI, and cgroup throttling parsers.

use super::*;

const STAT_PREV: &str = "\
cpu  1000 50 500 8000 100 10 40 300 200 10
cpu0 600 30 300 4000 50 5 20 150 100 5
cpu1 400 20 200 4000 50 5 20 150 100 5
ctxt 100000
btime 1700000000
";

const STAT_CURR: &str = "\
cpu  1250 60 600 8400 120 15 55 400 250 15
cpu0 750 35 350 4200 60 8 27 200 125 8
cpu1 500 25 250 4200 60 7 28 200 125 7
ctxt 105000
btime 1700000000
";

#[test]
fn proc_stat_and_cpu_sample_percentages() {
    let prev = parse_proc_stat(STAT_PREV).expect("parse prev");
    let curr = parse_proc_stat(STAT_CURR).expect("parse curr");
    assert_eq!(prev.btime, 1_700_000_000);
    assert_eq!(curr.per_cpu.len(), 2);

    let load = parse_proc_loadavg("0.42 0.31 0.25 3/212 9981");
    let sample = compute_cpu_sample(&prev, &curr, 2.0, load, 12.5, Some((4, 20_000)));
    let sum = sample.user_pct
        + sample.nice_pct
        + sample.system_pct
        + sample.idle_pct
        + sample.iowait_pct
        + sample.irq_pct
        + sample.softirq_pct
        + sample.steal_pct
        + sample.guest_pct;
    assert!((sum - 100.0).abs() < 1e-6);
    assert!((sample.steal_pct - (100.0 * 100.0 / 900.0)).abs() < 1e-6);
    assert!((sample.context_switches_per_s - 2500.0).abs() < 1e-6);
    assert_eq!(sample.runnable_tasks, 3);
    assert_eq!(sample.total_tasks, 212);
    assert_eq!(sample.cgroup_nr_throttled_delta, Some(4));
    assert_eq!(sample.cgroup_throttled_us_delta, Some(20_000));
    assert_eq!(sample.per_cpu.len(), 2);
}

#[test]
fn cpu_sample_handles_zero_delta_safely() {
    let snap = parse_proc_stat(STAT_PREV).expect("parse");
    let sample = compute_cpu_sample(&snap, &snap, 0.0, None, f64::NAN, None);
    assert_eq!(sample.user_pct, 0.0);
    assert_eq!(sample.idle_pct, 0.0);
    assert_eq!(sample.context_switches_per_s, 0.0);
    assert_eq!(sample.run_delay_ms_per_s, 0.0);
}

#[test]
fn parse_proc_stat_rejects_missing_aggregate() {
    assert!(parse_proc_stat("ctxt 42\nbtime 1700000000\n").is_err());
}

#[test]
fn schedstat_versions_15_16_17() {
    for ver in [15u32, 16, 17] {
        let prev_txt = format!(
            "version {ver}\ntimestamp 4294900000\n\
             cpu0 1 2 3 4 5 6 100000000 20000000 500\n\
             domain0 03 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20\n\
             cpu1 1 2 3 4 5 6 200000000 30000000 600\n"
        );
        let curr_txt = format!(
            "version {ver}\ntimestamp 4294902000\n\
             cpu0 1 2 3 4 5 6 150000000 35000000 550\n\
             domain0 03 1 2 3 4\n\
             cpu1 1 2 3 4 5 6 250000000 45000000 650\n"
        );
        let prev = parse_proc_schedstat(&prev_txt);
        let curr = parse_proc_schedstat(&curr_txt);
        assert_eq!(curr.version, ver);
        assert_eq!(curr.per_cpu[&0].rq_cpu_time_ns, 150_000_000);
        assert_eq!(curr.per_cpu[&0].run_delay_ns, 35_000_000);
        let rate = compute_run_delay_ms_per_s(&prev, &curr, 2.0);
        assert!((rate - 15.0).abs() < 1e-6);
    }
}

#[test]
fn psi_with_and_without_full() {
    let cpu_old = "some avg10=4.50 avg60=2.10 avg300=1.00 total=123456\n";
    let m_old = parse_psi(cpu_old).expect("parse cpu psi without full");
    assert!((m_old.some_avg10 - 4.50).abs() < 1e-6);
    assert_eq!(m_old.some_total_us, 123_456);
    assert!(m_old.full_avg10.is_none());

    let io_new = "some avg10=1.20 avg60=0.80 avg300=0.40 total=5000\n\
                  full avg10=0.50 avg60=0.25 avg300=0.10 total=2000\n";
    let m_new = parse_psi(io_new).expect("parse io psi with full");
    assert_eq!(m_new.full_avg10, Some(0.50));
    assert_eq!(m_new.full_total_us, Some(2000));
}

#[test]
fn cgroup_v2_and_v1_cpu_stat() {
    let v2 = "usage_usec 9000\nnr_periods 50\nnr_throttled 7\nthrottled_usec 42000\n";
    assert_eq!(parse_cgroup_cpu_stat(v2), Some((7, 42_000)));

    let v1 = "nr_periods 50\nnr_throttled 3\nthrottled_time 15000000\n";
    assert_eq!(parse_cgroup_cpu_stat(v1), Some((3, 15_000)));

    let root_no_throttle = "usage_usec 1000\nuser_usec 500\nsystem_usec 500\n";
    assert_eq!(parse_cgroup_cpu_stat(root_no_throttle), None);
}
