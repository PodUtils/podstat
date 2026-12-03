// SPDX-License-Identifier: 0BSD
//! Pure-Rust CPU, steal, scheduler delay, loadavg, PSI, and cgroup throttling parsers and readers.

use podstat_schema::telemetry::{CpuCoreSample, CpuSample, PsiMetric, PsiSample};
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Raw tick counters from one `cpu` or `cpu<N>` row in `/proc/stat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawCpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
    pub guest: u64,
    pub guest_nice: u64,
}

/// Parsed snapshot of `/proc/stat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawProcStat {
    pub total: RawCpuTimes,
    pub per_cpu: BTreeMap<u32, RawCpuTimes>,
    pub ctxt: u64,
    pub btime: i64,
}

/// Per-CPU counters from `/proc/schedstat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSchedstatCpu {
    pub rq_cpu_time_ns: u64,
    pub run_delay_ns: u64,
    pub pcount: u64,
}

/// Parsed snapshot of `/proc/schedstat` across kernel versions 15, 16, and 17.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSchedstat {
    pub version: u32,
    pub per_cpu: BTreeMap<u32, RawSchedstatCpu>,
}

fn parse_cpu_fields(fields: &[&str]) -> Option<RawCpuTimes> {
    if fields.len() < 4 {
        return None;
    }
    let get = |idx: usize| -> Result<u64, ()> {
        match fields.get(idx) {
            Some(tok) => tok.parse::<u64>().map_err(|_| ()),
            None => Ok(0),
        }
    };
    Some(RawCpuTimes {
        user: get(0).ok()?,
        nice: get(1).ok()?,
        system: get(2).ok()?,
        idle: get(3).ok()?,
        iowait: get(4).ok()?,
        irq: get(5).ok()?,
        softirq: get(6).ok()?,
        steal: get(7).ok()?,
        guest: get(8).ok()?,
        guest_nice: get(9).ok()?,
    })
}

/// Parse `/proc/stat` into aggregate ticks, per-vCPU ticks, context switches, and boot time.
pub fn parse_proc_stat(text: &str) -> Result<RawProcStat, String> {
    let mut out = RawProcStat::default();
    let mut saw_total = false;

    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else {
            continue;
        };
        if tag == "cpu" {
            let fields: Vec<&str> = parts.collect();
            let parsed =
                parse_cpu_fields(&fields).ok_or_else(|| "invalid aggregate cpu line in /proc/stat".to_string())?;
            out.total = parsed;
            saw_total = true;
        } else if let Some(idx_str) = tag.strip_prefix("cpu")
            && let Ok(cpu_idx) = idx_str.parse::<u32>()
        {
            let fields: Vec<&str> = parts.collect();
            if let Some(parsed) = parse_cpu_fields(&fields) {
                out.per_cpu.insert(cpu_idx, parsed);
            }
        } else if tag == "ctxt"
            && let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok())
        {
            out.ctxt = val;
        } else if tag == "btime"
            && let Some(val) = parts.next().and_then(|v| v.parse::<i64>().ok())
        {
            out.btime = val;
        }
    }

    if !saw_total {
        return Err("missing aggregate cpu line in /proc/stat".to_string());
    }
    Ok(out)
}

fn compute_core_pcts(cpu: u32, prev: &RawCpuTimes, curr: &RawCpuTimes) -> CpuCoreSample {
    let d_guest = curr.guest.saturating_sub(prev.guest);
    let d_guest_nice = curr.guest_nice.saturating_sub(prev.guest_nice);
    let d_user = curr.user.saturating_sub(prev.user).saturating_sub(d_guest);
    let d_nice = curr.nice.saturating_sub(prev.nice).saturating_sub(d_guest_nice);
    let d_system = curr.system.saturating_sub(prev.system);
    let d_idle = curr.idle.saturating_sub(prev.idle);
    let d_iowait = curr.iowait.saturating_sub(prev.iowait);
    let d_irq = curr.irq.saturating_sub(prev.irq);
    let d_softirq = curr.softirq.saturating_sub(prev.softirq);
    let d_steal = curr.steal.saturating_sub(prev.steal);
    let d_guest_all = d_guest.saturating_add(d_guest_nice);

    let total = d_user
        .saturating_add(d_nice)
        .saturating_add(d_system)
        .saturating_add(d_idle)
        .saturating_add(d_iowait)
        .saturating_add(d_irq)
        .saturating_add(d_softirq)
        .saturating_add(d_steal)
        .saturating_add(d_guest_all);

    if total == 0 {
        return CpuCoreSample { cpu, ..CpuCoreSample::default() };
    }
    let denom = total as f64;
    let pct = |v: u64| ((v as f64) * 100.0 / denom).clamp(0.0, 100.0);

    CpuCoreSample {
        cpu,
        user_pct: pct(d_user),
        nice_pct: pct(d_nice),
        system_pct: pct(d_system),
        idle_pct: pct(d_idle),
        iowait_pct: pct(d_iowait),
        irq_pct: pct(d_irq),
        softirq_pct: pct(d_softirq),
        steal_pct: pct(d_steal),
        guest_pct: pct(d_guest_all),
    }
}

/// Compute aggregate and per-vCPU utilization percentages from two `/proc/stat` snapshots.
pub fn compute_cpu_sample(
    prev: &RawProcStat,
    curr: &RawProcStat,
    dt_s: f64,
    loadavg: Option<(f64, f64, f64, u32, u32)>,
    run_delay_ms_per_s: f64,
    cgroup_delta: Option<(u64, u64)>,
) -> CpuSample {
    let agg = compute_core_pcts(0, &prev.total, &curr.total);
    let mut per_cpu = Vec::with_capacity(curr.per_cpu.len());
    for (&cpu_idx, curr_core) in &curr.per_cpu {
        if let Some(prev_core) = prev.per_cpu.get(&cpu_idx) {
            per_cpu.push(compute_core_pcts(cpu_idx, prev_core, curr_core));
        }
    }
    let (load1, load5, load15, runnable_tasks, total_tasks) = loadavg.unwrap_or((0.0, 0.0, 0.0, 0, 0));
    let context_switches_per_s = if dt_s > 0.0 { (curr.ctxt.saturating_sub(prev.ctxt) as f64) / dt_s } else { 0.0 };
    let (cgroup_nr_throttled_delta, cgroup_throttled_us_delta) = match cgroup_delta {
        Some((nr, us)) => (Some(nr), Some(us)),
        None => (None, None),
    };

    CpuSample {
        user_pct: agg.user_pct,
        nice_pct: agg.nice_pct,
        system_pct: agg.system_pct,
        idle_pct: agg.idle_pct,
        iowait_pct: agg.iowait_pct,
        irq_pct: agg.irq_pct,
        softirq_pct: agg.softirq_pct,
        steal_pct: agg.steal_pct,
        guest_pct: agg.guest_pct,
        per_cpu,
        load1,
        load5,
        load15,
        runnable_tasks,
        total_tasks,
        context_switches_per_s,
        run_delay_ms_per_s: if run_delay_ms_per_s.is_finite() && run_delay_ms_per_s >= 0.0 {
            run_delay_ms_per_s
        } else {
            0.0
        },
        cgroup_nr_throttled_delta,
        cgroup_throttled_us_delta,
    }
}

/// Parse `/proc/schedstat` for kernel versions 15, 16, and 17.
///
/// Each `cpu<N>` row has 9 numeric fields: numeric index 6 is `rq_cpu_time_ns`
/// and numeric index 7 is `run_delay_ns`. `domain<N>` lines are skipped.
pub fn parse_proc_schedstat(text: &str) -> RawSchedstat {
    let mut out = RawSchedstat::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else {
            continue;
        };
        if tag == "version" {
            if let Some(v) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                out.version = v;
            }
            continue;
        }
        let Some(idx_str) = tag.strip_prefix("cpu") else {
            continue;
        };
        let Ok(cpu_idx) = idx_str.parse::<u32>() else {
            continue;
        };
        let nums: Vec<u64> = parts.filter_map(|s| s.parse::<u64>().ok()).collect();
        if nums.len() >= 9 {
            out.per_cpu
                .insert(cpu_idx, RawSchedstatCpu { rq_cpu_time_ns: nums[6], run_delay_ns: nums[7], pcount: nums[8] });
        }
    }
    out
}

/// Compute aggregate scheduler run-queue wait in milliseconds per wall second.
pub fn compute_run_delay_ms_per_s(prev: &RawSchedstat, curr: &RawSchedstat, dt_s: f64) -> f64 {
    if dt_s <= 0.0 {
        return 0.0;
    }
    let mut delta_ns: u64 = 0;
    for (&cpu_idx, curr_cpu) in &curr.per_cpu {
        if let Some(prev_cpu) = prev.per_cpu.get(&cpu_idx) {
            delta_ns = delta_ns.saturating_add(curr_cpu.run_delay_ns.saturating_sub(prev_cpu.run_delay_ns));
        }
    }
    (delta_ns as f64 / 1_000_000.0) / dt_s
}

/// Parse `/proc/loadavg` into `(load1, load5, load15, runnable_tasks, total_tasks)`.
pub fn parse_proc_loadavg(text: &str) -> Option<(f64, f64, f64, u32, u32)> {
    let mut parts = text.split_whitespace();
    let l1 = parts.next()?.parse::<f64>().ok()?;
    let l5 = parts.next()?.parse::<f64>().ok()?;
    let l15 = parts.next()?.parse::<f64>().ok()?;
    let (run_str, tot_str) = parts.next()?.split_once('/')?;
    let runnable = run_str.parse::<u32>().ok()?;
    let total = tot_str.parse::<u32>().ok()?;
    Some((l1, l5, l15, runnable, total))
}

fn parse_psi_line(line: &str) -> Option<(f64, f64, f64, u64)> {
    let mut avg10 = None;
    let mut avg60 = None;
    let mut avg300 = None;
    let mut total = None;
    for tok in line.split_whitespace().skip(1) {
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        match k {
            "avg10" => avg10 = v.parse::<f64>().ok(),
            "avg60" => avg60 = v.parse::<f64>().ok(),
            "avg300" => avg300 = v.parse::<f64>().ok(),
            "total" => total = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    Some((avg10?, avg60?, avg300?, total?))
}

/// Parse a Linux `/proc/pressure/{cpu,memory,io}` document.
///
/// Handles kernels older than 5.13 where `/proc/pressure/cpu` omits the `full` line.
pub fn parse_psi(text: &str) -> Option<PsiMetric> {
    let mut some = None;
    let mut full = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("some ") {
            some = parse_psi_line(trimmed);
        } else if trimmed.starts_with("full ") {
            full = parse_psi_line(trimmed);
        }
    }
    let (some_avg10, some_avg60, some_avg300, some_total_us) = some?;
    let (full_avg10, full_avg60, full_avg300, full_total_us) = match full {
        Some((a10, a60, a300, tot)) => (Some(a10), Some(a60), Some(a300), Some(tot)),
        None => (None, None, None, None),
    };
    Some(PsiMetric {
        some_avg10,
        some_avg60,
        some_avg300,
        some_total_us,
        full_avg10,
        full_avg60,
        full_avg300,
        full_total_us,
    })
}

/// Parse cgroup v2 `cpu.stat` (`nr_throttled`, `throttled_usec`) or v1 (`throttled_time` ns -> us).
pub fn parse_cgroup_cpu_stat(text: &str) -> Option<(u64, u64)> {
    let mut nr_throttled = None;
    let mut throttled_usec = None;
    let mut throttled_time_ns = None;

    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "nr_throttled" => nr_throttled = Some(val),
            "throttled_usec" => throttled_usec = Some(val),
            "throttled_time" => throttled_time_ns = Some(val),
            _ => {}
        }
    }

    let nr = nr_throttled?;
    let us = throttled_usec.or_else(|| throttled_time_ns.map(|ns| ns / 1000))?;
    Some((nr, us))
}

/// Read `/proc/stat` on Linux.
#[cfg(target_os = "linux")]
pub fn read_proc_stat() -> Result<RawProcStat, String> {
    let text = fs::read_to_string("/proc/stat").map_err(|e| format!("read /proc/stat: {e}"))?;
    parse_proc_stat(&text)
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_stat() -> Result<RawProcStat, String> {
    Err("procfs cpu stats require linux".to_string())
}

/// Read `/proc/schedstat` on Linux when present.
#[cfg(target_os = "linux")]
pub fn read_proc_schedstat() -> Option<RawSchedstat> {
    let text = fs::read_to_string("/proc/schedstat").ok()?;
    Some(parse_proc_schedstat(&text))
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_schedstat() -> Option<RawSchedstat> {
    None
}

/// Read `/proc/loadavg` on Linux.
#[cfg(target_os = "linux")]
pub fn read_proc_loadavg() -> Option<(f64, f64, f64, u32, u32)> {
    let text = fs::read_to_string("/proc/loadavg").ok()?;
    parse_proc_loadavg(&text)
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_loadavg() -> Option<(f64, f64, f64, u32, u32)> {
    None
}

/// Read `/proc/pressure/{cpu,memory,io}` on Linux.
#[cfg(target_os = "linux")]
pub fn collect_psi() -> Option<PsiSample> {
    let cpu = fs::read_to_string("/proc/pressure/cpu").ok().and_then(|s| parse_psi(&s));
    let memory = fs::read_to_string("/proc/pressure/memory").ok().and_then(|s| parse_psi(&s));
    let io = fs::read_to_string("/proc/pressure/io").ok().and_then(|s| parse_psi(&s));
    if cpu.is_none() && memory.is_none() && io.is_none() {
        return None;
    }
    Some(PsiSample { cpu, memory, io })
}

#[cfg(not(target_os = "linux"))]
pub fn collect_psi() -> Option<PsiSample> {
    None
}

/// Read cgroup v2 or v1 `cpu.stat` throttling counters for the current cgroup on Linux.
#[cfg(target_os = "linux")]
pub fn read_cgroup_cpu_stat() -> Option<(u64, u64)> {
    if let Ok(cg) = fs::read_to_string("/proc/self/cgroup") {
        for line in cg.lines() {
            if let Some(rel) = line.strip_prefix("0::") {
                let rel_trimmed = rel.trim().trim_start_matches('/');
                let candidate = if rel_trimmed.is_empty() {
                    Path::new("/sys/fs/cgroup/cpu.stat").to_path_buf()
                } else {
                    Path::new("/sys/fs/cgroup").join(rel_trimmed).join("cpu.stat")
                };
                if let Ok(text) = fs::read_to_string(candidate)
                    && let Some(parsed) = parse_cgroup_cpu_stat(&text)
                {
                    return Some(parsed);
                }
            }
        }
    }
    for path in ["/sys/fs/cgroup/cpu.stat", "/sys/fs/cgroup/cpu/cpu.stat"] {
        if let Ok(text) = fs::read_to_string(path)
            && let Some(parsed) = parse_cgroup_cpu_stat(&text)
        {
            return Some(parsed);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub fn read_cgroup_cpu_stat() -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
