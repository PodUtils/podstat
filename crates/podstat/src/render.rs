// SPDX-License-Identifier: 0BSD
//! Pure terminal text renderers for summary, network, and rollup telemetry views.

use crate::paths::format_utc_ts;
use podstat_core::{format_bytes, format_rate_bps};
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertSeverity, AlertState, MetricRollupRow, NetRollupRow};
use podstat_schema::telemetry::{NetInterfaceSample, TelemetryFrame};
use podstat_store::{InterfaceSummary, RollupPeriod};
use std::fmt::Write as _;

/// Format a byte-per-second rate in decimal bit units (`bps`, `Kbps`, `Mbps`, `Gbps`).
pub fn format_bits_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 bps".to_string();
    }
    let bits = bytes_per_sec * 8.0;
    if bits >= 1_000_000_000.0 {
        format!("{:.2} Gbps", bits / 1_000_000_000.0)
    } else if bits >= 1_000_000.0 {
        format!("{:.2} Mbps", bits / 1_000_000.0)
    } else if bits >= 1_000.0 {
        format!("{:.1} Kbps", bits / 1_000.0)
    } else {
        format!("{bits:.0} bps")
    }
}

/// Format host uptime seconds into compact `Dd HHh MMm` text.
pub fn format_uptime(uptime_s: f64) -> String {
    if !uptime_s.is_finite() || uptime_s <= 0.0 {
        return "0m".to_string();
    }
    let total = uptime_s as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let mins = (total % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

/// Return a short human label for a rollup period.
pub const fn period_label(period: RollupPeriod) -> &'static str {
    match period {
        RollupPeriod::FiveMin => "5-minute",
        RollupPeriod::Hour => "hourly",
        RollupPeriod::Day => "daily",
        RollupPeriod::Month => "monthly",
        RollupPeriod::Year => "yearly",
        RollupPeriod::Top => "top-days",
    }
}

/// Return an uppercase label for alert severity.
pub const fn severity_label(severity: AlertSeverity) -> &'static str {
    match severity {
        AlertSeverity::Warn => "WARN",
        AlertSeverity::Critical => "CRIT",
    }
}

/// Render the default `podstat` summary screen combining DB totals and live metrics.
pub fn render_summary_text(
    frame: &TelemetryFrame,
    ifaces: &[InterfaceSummary],
    latest_canary: Option<&CanarySummary>,
    alerts: &[AlertState],
    db_loaded: bool,
) -> String {
    let mut out = String::with_capacity(2_048);
    let active_alerts: Vec<&AlertState> = alerts.iter().filter(|a| a.active).collect();
    let health_tag = if frame.health.degraded || !active_alerts.is_empty() { "DEGRADED" } else { "OK" };
    let source = if db_loaded { "db+live" } else { "live" };

    let _ = writeln!(
        out,
        "podstat  node={}  uptime={}  status={}  source={}",
        frame.node_id,
        format_uptime(frame.uptime_s),
        health_tag,
        source
    );
    out.push_str(&"-".repeat(76));
    out.push('\n');

    out.push_str("NETWORK\n");
    if !ifaces.is_empty() {
        let _ = writeln!(
            out,
            "  {:<14} {:>12} {:>12} {:>12} {:>12} {:>12}",
            "IFACE", "RX TOTAL", "TX TOTAL", "TOTAL", "RX RATE", "TX RATE"
        );
        for iface in ifaces {
            let live = frame.net.iter().find(|n| n.name == iface.name);
            let _ = writeln!(
                out,
                "  {:<14} {:>12} {:>12} {:>12} {:>12} {:>12}",
                iface.name,
                format_bytes(iface.rx_total),
                format_bytes(iface.tx_total),
                format_bytes(iface.rx_total.saturating_add(iface.tx_total)),
                format_bits_rate(live.map_or(0.0, |n| n.rx_bps)),
                format_bits_rate(live.map_or(0.0, |n| n.tx_bps)),
            );
        }
    } else if !frame.net.is_empty() {
        let _ = writeln!(
            out,
            "  {:<14} {:>12} {:>12} {:>12} {:>12}",
            "IFACE", "RX BYTES", "TX BYTES", "RX RATE", "TX RATE"
        );
        for n in &frame.net {
            let _ = writeln!(
                out,
                "  {:<14} {:>12} {:>12} {:>12} {:>12}",
                n.name,
                format_bytes(n.rx_bytes),
                format_bytes(n.tx_bytes),
                format_bits_rate(n.rx_bps),
                format_bits_rate(n.tx_bps),
            );
        }
    } else {
        out.push_str("  no active network interfaces found\n");
    }

    out.push_str("\nCPU & PRESSURE\n");
    if let Some(cpu) = &frame.cpu {
        let _ = writeln!(
            out,
            "  user {:5.1}%  sys {:5.1}%  iowait {:5.1}%  steal {:5.1}%  idle {:5.1}%  run_delay {:5.1} ms/s",
            cpu.user_pct, cpu.system_pct, cpu.iowait_pct, cpu.steal_pct, cpu.idle_pct, cpu.run_delay_ms_per_s
        );
        let _ = writeln!(
            out,
            "  loadavg {:.2} {:.2} {:.2}  tasks {}/{}  ctxt {:.0}/s",
            cpu.load1, cpu.load5, cpu.load15, cpu.runnable_tasks, cpu.total_tasks, cpu.context_switches_per_s
        );
    } else {
        out.push_str("  cpu counters unavailable on this host\n");
    }
    if let Some(psi) = &frame.psi {
        let c = psi.cpu.as_ref().map_or(0.0, |m| m.some_avg10);
        let m = psi.memory.as_ref().map_or(0.0, |m| m.some_avg10);
        let io = psi.io.as_ref().map_or(0.0, |m| m.some_avg10);
        let _ = writeln!(out, "  psi some avg10: cpu {c:.2}%  mem {m:.2}%  io {io:.2}%");
    }

    out.push_str("\nMEMORY\n");
    if let Some(mem) = &frame.mem {
        let pct = if mem.total_bytes > 0 { (mem.used_bytes as f64 / mem.total_bytes as f64) * 100.0 } else { 0.0 };
        let swap_used = mem.swap_total_bytes.saturating_sub(mem.swap_free_bytes);
        let _ = writeln!(
            out,
            "  used {} / {} ({:.1}%)  avail {}  swap {} / {}",
            format_bytes(mem.used_bytes),
            format_bytes(mem.total_bytes),
            pct,
            format_bytes(mem.available_bytes),
            format_bytes(swap_used),
            format_bytes(mem.swap_total_bytes),
        );
        if let Some(zs) = &mem.zswap {
            let _ = writeln!(
                out,
                "  zswap enabled={}  compressor={}  ratio={}",
                zs.enabled,
                zs.compressor.as_deref().unwrap_or("-"),
                zs.compression_ratio.map_or_else(|| "-".to_string(), |r| format!("{r:.2}x"))
            );
        }
    } else {
        out.push_str("  memory counters unavailable on this host\n");
    }

    out.push_str("\nSTORAGE\n");
    if !frame.disks.is_empty() {
        let _ = writeln!(
            out,
            "  {:<12} {:>8} {:>8} {:>10} {:>10} {:>8} {:>6}",
            "DEVICE", "R IOPS", "W IOPS", "READ", "WRITE", "AWAIT", "UTIL"
        );
        for d in frame.disks.iter().take(6) {
            let _ = writeln!(
                out,
                "  {:<12} {:>8.1} {:>8.1} {:>10} {:>10} {:>6.1}ms {:>5.1}%",
                d.name,
                d.read_iops,
                d.write_iops,
                format_rate_bps(d.read_bps),
                format_rate_bps(d.write_bps),
                d.await_ms,
                d.util_pct,
            );
        }
    }
    if !frame.mounts.is_empty() {
        let _ = writeln!(out, "  {:<18} {:<10} {:>12} {:>12} {:>7}", "MOUNT", "FS", "TOTAL", "AVAIL", "USED");
        for m in frame.mounts.iter().take(6) {
            let _ = writeln!(
                out,
                "  {:<18} {:<10} {:>12} {:>12} {:>6.1}%",
                m.mountpoint,
                m.fs_type,
                format_bytes(m.total_bytes),
                format_bytes(m.avail_bytes),
                m.used_pct,
            );
        }
    }

    if let Some(c) = latest_canary.or(frame.canary.as_ref()) {
        out.push_str("\nCANARY\n");
        let _ = writeln!(
            out,
            "  ratio {:.2}  cpu_wall {:.2}  regime {}  degraded={}",
            c.canary_ratio, c.cpu_wall_ratio, c.regime, c.degraded
        );
    }

    out.push_str("\nHEALTH & ALERTS\n");
    let kmsg_total: u64 = frame.health.counts.values().copied().sum();
    let _ = writeln!(
        out,
        "  kmsg available={}  events={}  active_alerts={}",
        frame.health.kmsg_available,
        kmsg_total,
        active_alerts.len()
    );
    for alert in active_alerts.iter().take(5) {
        let _ = writeln!(out, "  [{}] {} - {}", severity_label(alert.severity), alert.key, alert.message);
    }
    out
}

/// Render network rollup rows (`-5`, `-H`, `-d`, `-m`, `-y`, `-t`).
pub fn render_net_rollups_text(period: RollupPeriod, rows: &[NetRollupRow], iface_filter: Option<&str>) -> String {
    let mut out = String::new();
    let title = period_label(period);
    match iface_filter {
        Some(name) => {
            let _ = writeln!(out, "Network {title} rollups (iface={name})");
        }
        None => {
            let _ = writeln!(out, "Network {title} rollups");
        }
    }
    if rows.is_empty() {
        out.push_str("  no rollup data recorded yet (run `podstat daemon` to collect history)\n");
        return out;
    }
    let _ = writeln!(
        out,
        "  {:<18} {:<12} {:>12} {:>12} {:>12} {:>12} {:>12}",
        "PERIOD", "IFACE", "RX", "TX", "TOTAL", "RX MAX", "TX MAX"
    );
    for row in rows {
        let total = row.rx_bytes.saturating_add(row.tx_bytes);
        let _ = writeln!(
            out,
            "  {:<18} {:<12} {:>12} {:>12} {:>12} {:>12} {:>12}",
            format_utc_ts(row.ts_s, Some(period)),
            row.iface,
            format_bytes(row.rx_bytes),
            format_bytes(row.tx_bytes),
            format_bytes(total),
            format_bits_rate(row.rx_max_bps as f64),
            format_bits_rate(row.tx_max_bps as f64),
        );
    }
    out
}

/// Render metric rollup rows with mean and tail quantiles (`p50`/`p95`/`p99`/`max`).
pub fn render_metric_rollups_text(period: RollupPeriod, rows: &[MetricRollupRow]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Metric {} rollups", period_label(period));
    if rows.is_empty() {
        out.push_str("  no metric rollups recorded yet\n");
        return out;
    }
    let _ = writeln!(
        out,
        "  {:<18} {:<20} {:>7} {:>8} {:>8} {:>8} {:>8}",
        "PERIOD", "SERIES", "MEAN", "P50", "P95", "P99", "MAX"
    );
    for r in rows {
        let _ = writeln!(
            out,
            "  {:<18} {:<20} {:>7.2} {:>8.2} {:>8.2} {:>8.2} {:>8.2}",
            format_utc_ts(r.ts_s, Some(period)),
            r.series,
            r.mean,
            r.p50,
            r.p95,
            r.p99,
            r.max,
        );
    }
    out
}

/// Render the `podstat --net [IFACE]` view.
#[allow(clippy::too_many_arguments)]
pub fn render_net_view_text(
    ifaces: &[InterfaceSummary],
    live: &[NetInterfaceSample],
    five_m: &[NetRollupRow],
    hour: &[NetRollupRow],
    day: &[NetRollupRow],
    month: &[NetRollupRow],
    top: &[NetRollupRow],
    filter: Option<&str>,
) -> String {
    let mut out = String::new();
    match filter {
        Some(name) => {
            let _ = writeln!(out, "Interface summary: {name}");
        }
        None => out.push_str("Network interfaces\n"),
    }
    let _ = writeln!(
        out,
        "  {:<14} {:<6} {:>12} {:>12} {:>12} {:>12}",
        "IFACE", "STATE", "RX TOTAL", "TX TOTAL", "RX RATE", "TX RATE"
    );

    let mut rendered_any = false;
    for iface in ifaces {
        if filter.is_some_and(|f| f != iface.name) {
            continue;
        }
        rendered_any = true;
        let sample = live.iter().find(|n| n.name == iface.name);
        let state = sample.map_or("db", |n| if n.oper_up { "up" } else { "down" });
        let _ = writeln!(
            out,
            "  {:<14} {:<6} {:>12} {:>12} {:>12} {:>12}",
            iface.name,
            state,
            format_bytes(iface.rx_total),
            format_bytes(iface.tx_total),
            format_bits_rate(sample.map_or(0.0, |n| n.rx_bps)),
            format_bits_rate(sample.map_or(0.0, |n| n.tx_bps)),
        );
    }
    if !rendered_any {
        for n in live {
            if filter.is_some_and(|f| f != n.name) {
                continue;
            }
            rendered_any = true;
            let state = if n.oper_up { "up" } else { "down" };
            let _ = writeln!(
                out,
                "  {:<14} {:<6} {:>12} {:>12} {:>12} {:>12}",
                n.name,
                state,
                format_bytes(n.rx_bytes),
                format_bytes(n.tx_bytes),
                format_bits_rate(n.rx_bps),
                format_bits_rate(n.tx_bps),
            );
        }
    }
    if !rendered_any {
        out.push_str("  no matching interface found\n");
    }

    for (period, rows) in [
        (RollupPeriod::FiveMin, five_m),
        (RollupPeriod::Hour, hour),
        (RollupPeriod::Day, day),
        (RollupPeriod::Month, month),
        (RollupPeriod::Top, top),
    ] {
        if !rows.is_empty() {
            out.push('\n');
            out.push_str(&render_net_rollups_text(period, rows, filter));
        }
    }
    out
}
