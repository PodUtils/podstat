// SPDX-License-Identifier: 0BSD
//! Pure terminal text renderers for CPU, disk I/O, memory, and kernel health views.

use crate::paths::format_utc_ts;
use crate::render::{render_metric_rollups_text, severity_label};
use podstat_core::{format_bytes, format_rate_bps};
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertState, MetricRollupRow};
use podstat_schema::telemetry::{KmsgEvent, TelemetryFrame};
use podstat_store::RollupPeriod;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Render the `podstat --cpu` view.
pub fn render_cpu_view_text(
    frame: &TelemetryFrame,
    period: RollupPeriod,
    rollups: &[MetricRollupRow],
    canaries: &[CanarySummary],
) -> String {
    let mut out = String::new();
    out.push_str("CPU, Steal, Scheduling Delay, and PSI\n");
    if let Some(cpu) = &frame.cpu {
        let _ = writeln!(
            out,
            "  user {:5.1}%  nice {:5.1}%  sys {:5.1}%  iowait {:5.1}%  irq {:5.1}%  softirq {:5.1}%  steal {:5.1}%  idle {:5.1}%",
            cpu.user_pct,
            cpu.nice_pct,
            cpu.system_pct,
            cpu.iowait_pct,
            cpu.irq_pct,
            cpu.softirq_pct,
            cpu.steal_pct,
            cpu.idle_pct
        );
        let _ = writeln!(
            out,
            "  run_delay {:.2} ms/s  loadavg {:.2} {:.2} {:.2}  tasks {}/{}  ctxt {:.0}/s",
            cpu.run_delay_ms_per_s,
            cpu.load1,
            cpu.load5,
            cpu.load15,
            cpu.runnable_tasks,
            cpu.total_tasks,
            cpu.context_switches_per_s
        );
        if let (Some(nr), Some(us)) = (cpu.cgroup_nr_throttled_delta, cpu.cgroup_throttled_us_delta) {
            let _ = writeln!(out, "  cgroup throttled_delta: nr={nr} time={us} us");
        }
    } else {
        out.push_str("  cpu counters unavailable\n");
    }

    if let Some(psi) = &frame.psi {
        out.push_str("\nPSI (some / full)\n");
        for (name, metric) in [("cpu", psi.cpu.as_ref()), ("memory", psi.memory.as_ref()), ("io", psi.io.as_ref())] {
            if let Some(m) = metric {
                let full = m.full_avg10.map_or_else(|| "-".to_string(), |v| format!("{v:.2}%"));
                let _ = writeln!(
                    out,
                    "  {:<8} some avg10={:5.2}% avg60={:5.2}% avg300={:5.2}%  full avg10={full}",
                    name, m.some_avg10, m.some_avg60, m.some_avg300
                );
            }
        }
    }

    if !rollups.is_empty() {
        out.push('\n');
        out.push_str(&render_metric_rollups_text(period, rollups));
    }

    if !canaries.is_empty() {
        out.push_str("\nCanary Baseline Trend\n");
        let _ = writeln!(out, "  {:<20} {:>8} {:>9} {:<24} {:>8}", "TIME", "RATIO", "CPU/WALL", "REGIME", "DEGRADED");
        for c in canaries {
            let _ = writeln!(
                out,
                "  {:<20} {:>8.2} {:>9.2} {:<24} {:>8}",
                format_utc_ts(c.ts_ms.div_euclid(1_000), None),
                c.canary_ratio,
                c.cpu_wall_ratio,
                c.regime,
                c.degraded
            );
        }
    }
    out
}

/// Render the `podstat --io` view.
pub fn render_io_view_text(
    frame: &TelemetryFrame,
    period: RollupPeriod,
    rollups: &[MetricRollupRow],
    canaries: &[CanarySummary],
) -> String {
    let mut out = String::new();
    out.push_str("Disk I/O\n");
    if frame.disks.is_empty() {
        out.push_str("  no block devices reported\n");
    } else {
        let _ = writeln!(
            out,
            "  {:<12} {:>7} {:>7} {:>10} {:>10} {:>7} {:>7} {:>7} {:>6} {:>6}",
            "DEV", "R IOPS", "W IOPS", "READ", "WRITE", "R_AWT", "W_AWT", "AWAIT", "AVGQU", "UTIL"
        );
        for d in &frame.disks {
            let _ = writeln!(
                out,
                "  {:<12} {:>7.1} {:>7.1} {:>10} {:>10} {:>6.1}m {:>6.1}m {:>6.1}m {:>6.2} {:>5.1}%",
                d.name,
                d.read_iops,
                d.write_iops,
                format_rate_bps(d.read_bps),
                format_rate_bps(d.write_bps),
                d.r_await_ms,
                d.w_await_ms,
                d.await_ms,
                d.avg_queue_depth,
                d.util_pct,
            );
        }
    }

    out.push_str("\nMountpoints & Pools\n");
    if frame.mounts.is_empty() {
        out.push_str("  no mountpoints reported\n");
    } else {
        let _ = writeln!(
            out,
            "  {:<20} {:<10} {:>12} {:>12} {:>7} {:>6}",
            "MOUNTPOINT", "FS", "TOTAL", "AVAIL", "USED", "POOL"
        );
        for m in &frame.mounts {
            let _ = writeln!(
                out,
                "  {:<20} {:<10} {:>12} {:>12} {:>6.1}% {:>6}",
                m.mountpoint,
                m.fs_type,
                format_bytes(m.total_bytes),
                format_bytes(m.avail_bytes),
                m.used_pct,
                if m.is_pool { "yes" } else { "no" },
            );
        }
    }

    if !rollups.is_empty() {
        out.push('\n');
        out.push_str(&render_metric_rollups_text(period, rollups));
    }

    let fsync_rows: Vec<&CanarySummary> = canaries.iter().filter(|c| c.fsync_p50_ms.is_some()).collect();
    if !fsync_rows.is_empty() {
        out.push_str("\nStorage Fsync Canary\n");
        for c in fsync_rows {
            let _ = writeln!(
                out,
                "  {}  fsync_p50={:.2} ms  degraded={}",
                format_utc_ts(c.ts_ms.div_euclid(1_000), None),
                c.fsync_p50_ms.unwrap_or(0.0),
                c.degraded
            );
        }
    }
    out
}

/// Render the `podstat --mem` view.
pub fn render_mem_view_text(frame: &TelemetryFrame, period: RollupPeriod, rollups: &[MetricRollupRow]) -> String {
    let mut out = String::new();
    out.push_str("Memory, Swap, VMstat, and Zswap\n");
    let Some(mem) = &frame.mem else {
        out.push_str("  memory counters unavailable\n");
        if !rollups.is_empty() {
            out.push('\n');
            out.push_str(&render_metric_rollups_text(period, rollups));
        }
        return out;
    };
    let used_pct = if mem.total_bytes > 0 { (mem.used_bytes as f64 / mem.total_bytes as f64) * 100.0 } else { 0.0 };
    let swap_used = mem.swap_total_bytes.saturating_sub(mem.swap_free_bytes);
    let _ = writeln!(
        out,
        "  total {}  used {} ({:.1}%)  avail {}",
        format_bytes(mem.total_bytes),
        format_bytes(mem.used_bytes),
        used_pct,
        format_bytes(mem.available_bytes),
    );
    let _ = writeln!(
        out,
        "  swap total {}  used {}  free {}",
        format_bytes(mem.swap_total_bytes),
        format_bytes(swap_used),
        format_bytes(mem.swap_free_bytes),
    );
    let _ = writeln!(
        out,
        "  dirty {}  writeback {}  slab {}  page_tables {}",
        format_bytes(mem.dirty_bytes),
        format_bytes(mem.writeback_bytes),
        format_bytes(mem.slab_bytes),
        format_bytes(mem.page_tables_bytes),
    );
    let _ = writeln!(
        out,
        "  vmstat pswpin {:.1}/s  pswpout {:.1}/s  pgmajfault {:.1}/s  oom_kill_delta {}",
        mem.pswpin_per_s, mem.pswpout_per_s, mem.pgmajfault_per_s, mem.oom_kill_delta
    );
    if let Some(zs) = &mem.zswap {
        let _ = writeln!(
            out,
            "  zswap enabled={}  compressor={}  pool={}  ratio={}  in_delta={}  out_delta={}",
            zs.enabled,
            zs.compressor.as_deref().unwrap_or("-"),
            zs.pool_total_size_bytes.map_or_else(|| "-".to_string(), format_bytes),
            zs.compression_ratio.map_or_else(|| "-".to_string(), |r| format!("{r:.2}x")),
            zs.zswpin_delta,
            zs.zswpout_delta,
        );
    }
    if !rollups.is_empty() {
        out.push('\n');
        out.push_str(&render_metric_rollups_text(period, rollups));
    }
    out
}

/// Render the `podstat --health` view.
pub fn render_health_view_text(
    frame: &TelemetryFrame,
    counts: &BTreeMap<String, u64>,
    last_ts: &BTreeMap<String, i64>,
    events: &[KmsgEvent],
    alerts: &[AlertState],
) -> String {
    let mut out = String::new();
    out.push_str("Kernel Health & Watchdog\n");
    let _ = writeln!(out, "  kmsg available: {}", frame.health.kmsg_available);
    if let Some(note) = &frame.health.kmsg_note {
        let _ = writeln!(out, "  kmsg note: {note}");
    }

    if counts.is_empty() {
        out.push_str("  kernel stall and error counts: none recorded\n");
    } else {
        let _ = writeln!(out, "  {:<18} {:>8}  {:<20}", "KIND", "COUNT", "LAST SEEN");
        for (kind, count) in counts {
            let last = last_ts.get(kind).map_or_else(|| "-".to_string(), |ts| format_utc_ts(*ts, None));
            let _ = writeln!(out, "  {:<18} {:>8}  {:<20}", kind, count, last);
        }
    }

    if !events.is_empty() {
        out.push_str("\nRecent Kernel Events\n");
        for ev in events.iter().take(20) {
            let dur = ev.duration_ns.map_or_else(String::new, |ns| format!(" ({:.2}ms)", ns as f64 / 1_000_000.0));
            let _ =
                writeln!(out, "  {} [{}]{} {}", format_utc_ts(ev.ts_unix_s, None), ev.kind.as_str(), dur, ev.message);
        }
    }

    out.push_str("\nActive Alerts\n");
    let active: Vec<&AlertState> = alerts.iter().filter(|a| a.active).collect();
    if active.is_empty() {
        out.push_str("  none\n");
    } else {
        for a in active {
            let _ = writeln!(
                out,
                "  [{}] {} (since {}) - {}",
                severity_label(a.severity),
                a.key,
                a.opened_at_s.map_or_else(|| "-".to_string(), |t| format_utc_ts(t, None)),
                a.message
            );
        }
    }
    out
}
