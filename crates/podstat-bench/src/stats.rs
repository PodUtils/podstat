// SPDX-License-Identifier: 0BSD
//! Timing, quantile, and `/proc/self/schedstat` helpers for benchmark probes.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Returns the current Unix timestamp in milliseconds.
pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Returns the current Unix timestamp in nanoseconds.
pub fn now_unix_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

/// Computes a linear-interpolated percentile from a non-empty sorted slice.
///
/// `p` is clamped to `[0.0, 1.0]`. Returns `0.0` for an empty slice.
pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let clamped = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
    let max_idx = sorted.len() - 1;
    if max_idx == 0 {
        return sorted[0];
    }
    let pos = clamped * (max_idx as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - (lo as f64);
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    }
}

/// Sorts finite sample values in ascending order, dropping NaN values.
pub fn sorted_finite(samples: &[f64]) -> Vec<f64> {
    let mut vals: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    vals.sort_by(f64::total_cmp);
    vals
}

/// Parses the second field (`run_delay` in nanoseconds) from `/proc/self/schedstat`.
pub fn parse_proc_schedstat_run_delay_ns(content: &str) -> Option<u64> {
    let mut fields = content.split_whitespace();
    let _run_time = fields.next()?;
    let run_delay = fields.next()?;
    run_delay.parse::<u64>().ok()
}

/// Reads the calling thread's cumulative scheduler wait delay in nanoseconds.
#[cfg(target_os = "linux")]
pub fn read_self_schedstat_run_delay_ns() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/self/schedstat").ok()?;
    parse_proc_schedstat_run_delay_ns(&content)
}

/// Returns `None` on non-Linux hosts where `/proc/self/schedstat` does not exist.
#[cfg(not(target_os = "linux"))]
pub fn read_self_schedstat_run_delay_ns() -> Option<u64> {
    None
}

/// Paired wall-clock, thread-CPU, and scheduler-wait snapshot.
#[derive(Debug, Clone, Copy)]
pub struct ThreadClockStart {
    wall_instant: Instant,
    #[cfg(target_os = "linux")]
    wall_mono_ns: Option<u128>,
    thread_cpu_ns: Option<u128>,
    sched_wait_ns: Option<u64>,
}

/// Measured deltas between two thread clock snapshots.
#[derive(Debug, Clone, Copy)]
pub struct ThreadClockDelta {
    pub wall_ms: f64,
    pub thread_cpu_ms: f64,
    pub sched_wait_ms: f64,
}

impl ThreadClockStart {
    /// Captures the starting timestamps for a CPU measurement interval.
    ///
    /// Samples wall time before thread CPU time so the CPU interval stays inside
    /// the wall interval.
    pub fn capture() -> Self {
        let sched_wait_ns = read_self_schedstat_run_delay_ns();
        let wall_instant = Instant::now();
        #[cfg(target_os = "linux")]
        let wall_mono_ns = linux_clock_ns(libc::CLOCK_MONOTONIC);
        let thread_cpu_ns = read_thread_cpu_ns();
        Self {
            wall_instant,
            #[cfg(target_os = "linux")]
            wall_mono_ns,
            thread_cpu_ns,
            sched_wait_ns,
        }
    }

    /// Captures the ending timestamps and returns elapsed milliseconds.
    pub fn elapsed(&self) -> ThreadClockDelta {
        let end_cpu_ns = read_thread_cpu_ns();
        #[cfg(target_os = "linux")]
        let end_mono_ns = linux_clock_ns(libc::CLOCK_MONOTONIC);
        let fallback_wall_ns = self.wall_instant.elapsed().as_nanos();
        let end_sched_ns = read_self_schedstat_run_delay_ns();

        #[cfg(target_os = "linux")]
        let wall_ns = match (self.wall_mono_ns, end_mono_ns) {
            (Some(start), Some(end)) => end.saturating_sub(start),
            _ => fallback_wall_ns,
        };
        #[cfg(not(target_os = "linux"))]
        let wall_ns = fallback_wall_ns;

        let wall_ms = (wall_ns as f64) / 1_000_000.0;
        let thread_cpu_ms = match (self.thread_cpu_ns, end_cpu_ns) {
            (Some(start), Some(end)) => (end.saturating_sub(start) as f64) / 1_000_000.0,
            _ => wall_ms,
        };
        let sched_wait_ms = match (self.sched_wait_ns, end_sched_ns) {
            (Some(start), Some(end)) => (end.saturating_sub(start) as f64) / 1_000_000.0,
            _ => 0.0,
        };
        ThreadClockDelta { wall_ms, thread_cpu_ms, sched_wait_ms }
    }
}

#[cfg(target_os = "linux")]
fn linux_clock_ns(clock_id: libc::clockid_t) -> Option<u128> {
    // SAFETY: `ts` is a POD C struct initialized before calling `clock_gettime`.
    let mut ts: libc::timespec = unsafe { core::mem::zeroed() };
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let sec = (ts.tv_sec as i64).max(0) as u128;
    #[allow(clippy::unnecessary_cast)]
    let nsec = (ts.tv_nsec as i64).max(0) as u128;
    Some(sec * 1_000_000_000 + nsec)
}

#[cfg(target_os = "linux")]
fn read_thread_cpu_ns() -> Option<u128> {
    linux_clock_ns(libc::CLOCK_THREAD_CPUTIME_ID)
}

#[cfg(not(target_os = "linux"))]
fn read_thread_cpu_ns() -> Option<u128> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_interpolation_and_edges() {
        assert_eq!(percentile_sorted(&[], 0.5), 0.0);
        assert_eq!(percentile_sorted(&[42.0], 0.95), 42.0);
        let vals = [10.0, 20.0, 30.0, 40.0, 50.0];
        assert!((percentile_sorted(&vals, 0.0) - 10.0).abs() < 1e-9);
        assert!((percentile_sorted(&vals, 0.5) - 30.0).abs() < 1e-9);
        assert!((percentile_sorted(&vals, 0.75) - 40.0).abs() < 1e-9);
        assert!((percentile_sorted(&vals, 1.0) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn parse_schedstat_extracts_run_delay() {
        assert_eq!(parse_proc_schedstat_run_delay_ns("123456789 987654 42\n"), Some(987_654));
        assert_eq!(parse_proc_schedstat_run_delay_ns("123456789"), None);
        assert_eq!(parse_proc_schedstat_run_delay_ns("bad value 1"), None);
    }
}
