// SPDX-License-Identifier: 0BSD
//! Pure Prometheus text exposition renderer for host telemetry snapshots.

use podstat_schema::telemetry::{PsiMetric, TelemetryFrame};
use podstat_store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Render a `TelemetryFrame` and optional persisted store state as Prometheus text.
pub fn render_openmetrics(frame: &TelemetryFrame, store: Option<&Store>) -> String {
    let mut out = String::with_capacity(4_096);

    out.push_str("# HELP podstat_up Always 1 when podstat telemetry is reachable.\n");
    out.push_str("# TYPE podstat_up gauge\n");
    out.push_str("podstat_up 1\n");

    render_net_metrics(&mut out, frame);
    render_cpu_metrics(&mut out, frame);
    render_psi_metrics(&mut out, frame);
    render_mem_metrics(&mut out, frame);
    render_disk_and_mount_metrics(&mut out, frame);
    render_health_and_canary_metrics(&mut out, frame, store);

    out
}

fn render_net_metrics(out: &mut String, frame: &TelemetryFrame) {
    if frame.net.is_empty() {
        return;
    }
    out.push_str("# HELP podstat_net_rx_bytes_total Cumulative received bytes per interface.\n");
    out.push_str("# TYPE podstat_net_rx_bytes_total counter\n");
    for iface in &frame.net {
        let name = escape_label(&iface.name);
        let _ = writeln!(out, "podstat_net_rx_bytes_total{{iface=\"{name}\"}} {}", iface.rx_bytes);
    }

    out.push_str("# HELP podstat_net_tx_bytes_total Cumulative transmitted bytes per interface.\n");
    out.push_str("# TYPE podstat_net_tx_bytes_total counter\n");
    for iface in &frame.net {
        let name = escape_label(&iface.name);
        let _ = writeln!(out, "podstat_net_tx_bytes_total{{iface=\"{name}\"}} {}", iface.tx_bytes);
    }

    out.push_str("# HELP podstat_net_rx_bps Current receive rate in bytes per second.\n");
    out.push_str("# TYPE podstat_net_rx_bps gauge\n");
    for iface in &frame.net {
        let name = escape_label(&iface.name);
        let _ = writeln!(out, "podstat_net_rx_bps{{iface=\"{name}\"}} {:.2}", finite_or_zero(iface.rx_bps));
    }

    out.push_str("# HELP podstat_net_tx_bps Current transmit rate in bytes per second.\n");
    out.push_str("# TYPE podstat_net_tx_bps gauge\n");
    for iface in &frame.net {
        let name = escape_label(&iface.name);
        let _ = writeln!(out, "podstat_net_tx_bps{{iface=\"{name}\"}} {:.2}", finite_or_zero(iface.tx_bps));
    }
}

fn render_cpu_metrics(out: &mut String, frame: &TelemetryFrame) {
    let Some(cpu) = &frame.cpu else {
        return;
    };
    out.push_str("# HELP podstat_cpu_percent Aggregate CPU time percentage by mode.\n");
    out.push_str("# TYPE podstat_cpu_percent gauge\n");
    let modes = [
        ("user", cpu.user_pct),
        ("nice", cpu.nice_pct),
        ("system", cpu.system_pct),
        ("idle", cpu.idle_pct),
        ("iowait", cpu.iowait_pct),
        ("irq", cpu.irq_pct),
        ("softirq", cpu.softirq_pct),
        ("steal", cpu.steal_pct),
        ("guest", cpu.guest_pct),
    ];
    for (mode, val) in modes {
        let _ = writeln!(out, "podstat_cpu_percent{{mode=\"{mode}\"}} {:.3}", finite_or_zero(val));
    }

    out.push_str("# HELP podstat_cpu_steal_percent Aggregate hypervisor CPU steal percentage.\n");
    out.push_str("# TYPE podstat_cpu_steal_percent gauge\n");
    let _ = writeln!(out, "podstat_cpu_steal_percent {:.3}", finite_or_zero(cpu.steal_pct));

    out.push_str("# HELP podstat_cpu_run_delay_ms_per_sec Scheduler run-queue delay in milliseconds per second.\n");
    out.push_str("# TYPE podstat_cpu_run_delay_ms_per_sec gauge\n");
    let _ = writeln!(out, "podstat_cpu_run_delay_ms_per_sec {:.3}", finite_or_zero(cpu.run_delay_ms_per_s));
}

fn render_psi_metrics(out: &mut String, frame: &TelemetryFrame) {
    let Some(psi) = &frame.psi else {
        return;
    };
    let entries: [(&str, Option<&PsiMetric>); 3] =
        [("cpu", psi.cpu.as_ref()), ("memory", psi.memory.as_ref()), ("io", psi.io.as_ref())];
    if entries.iter().all(|(_, m)| m.is_none()) {
        return;
    }
    out.push_str("# HELP podstat_psi_some_avg10 Linux PSI some 10-second average percentage.\n");
    out.push_str("# TYPE podstat_psi_some_avg10 gauge\n");
    for (res, metric) in entries {
        if let Some(m) = metric {
            let _ = writeln!(out, "podstat_psi_some_avg10{{resource=\"{res}\"}} {:.3}", finite_or_zero(m.some_avg10));
        }
    }
}

fn render_mem_metrics(out: &mut String, frame: &TelemetryFrame) {
    let Some(mem) = &frame.mem else {
        return;
    };
    out.push_str("# HELP podstat_mem_used_bytes Used host memory in bytes.\n");
    out.push_str("# TYPE podstat_mem_used_bytes gauge\n");
    let _ = writeln!(out, "podstat_mem_used_bytes {}", mem.used_bytes);

    out.push_str("# HELP podstat_mem_available_bytes Available host memory in bytes.\n");
    out.push_str("# TYPE podstat_mem_available_bytes gauge\n");
    let _ = writeln!(out, "podstat_mem_available_bytes {}", mem.available_bytes);
}

fn render_disk_and_mount_metrics(out: &mut String, frame: &TelemetryFrame) {
    if !frame.disks.is_empty() {
        out.push_str("# HELP podstat_disk_await_ms Average block device I/O latency in milliseconds.\n");
        out.push_str("# TYPE podstat_disk_await_ms gauge\n");
        for disk in &frame.disks {
            let dev = escape_label(&disk.name);
            let _ = writeln!(out, "podstat_disk_await_ms{{device=\"{dev}\"}} {:.3}", finite_or_zero(disk.await_ms));
        }

        out.push_str("# HELP podstat_disk_util_percent Block device busy utilization percentage.\n");
        out.push_str("# TYPE podstat_disk_util_percent gauge\n");
        for disk in &frame.disks {
            let dev = escape_label(&disk.name);
            let _ = writeln!(out, "podstat_disk_util_percent{{device=\"{dev}\"}} {:.3}", finite_or_zero(disk.util_pct));
        }
    }

    if !frame.mounts.is_empty() {
        out.push_str("# HELP podstat_mount_used_percent Mounted filesystem used capacity percentage.\n");
        out.push_str("# TYPE podstat_mount_used_percent gauge\n");
        for mount in &frame.mounts {
            let mp = escape_label(&mount.mountpoint);
            let _ = writeln!(
                out,
                "podstat_mount_used_percent{{mountpoint=\"{mp}\"}} {:.3}",
                finite_or_zero(mount.used_pct)
            );
        }
    }
}

fn render_health_and_canary_metrics(out: &mut String, frame: &TelemetryFrame, store: Option<&Store>) {
    let mut kmsg_counts: BTreeMap<String, u64> = frame.health.counts.clone();
    if let Some(st) = store
        && let Ok((db_counts, _)) = st.query_kmsg_counts()
    {
        for (kind, count) in db_counts {
            let entry = kmsg_counts.entry(kind).or_insert(0);
            if count > *entry {
                *entry = count;
            }
        }
    }

    if !kmsg_counts.is_empty() {
        out.push_str("# HELP podstat_kmsg_events_total Matched kernel watchdog events by kind.\n");
        out.push_str("# TYPE podstat_kmsg_events_total counter\n");
        for (kind, count) in &kmsg_counts {
            let k = escape_label(kind);
            let _ = writeln!(out, "podstat_kmsg_events_total{{kind=\"{k}\"}} {count}");
        }
    }

    let canary_ratio = frame.canary.as_ref().map(|c| c.canary_ratio).or_else(|| {
        store.and_then(|st| st.query_canary_history(1).ok()).and_then(|rows| rows.first().map(|c| c.canary_ratio))
    });
    if let Some(ratio) = canary_ratio {
        out.push_str("# HELP podstat_canary_ratio Latest noisy-neighbor micro-canary baseline ratio.\n");
        out.push_str("# TYPE podstat_canary_ratio gauge\n");
        let _ = writeln!(out, "podstat_canary_ratio {:.4}", finite_or_zero(ratio));
    }

    let mut active_alert_keys: BTreeSet<String> =
        frame.health.active_alerts.iter().filter(|a| a.active).map(|a| a.key.clone()).collect();
    if let Some(st) = store
        && let Ok(db_alerts) = st.query_alerts()
    {
        for alert in db_alerts {
            if alert.active {
                active_alert_keys.insert(alert.key);
            }
        }
    }
    let active_count = active_alert_keys.len();
    out.push_str("# HELP podstat_active_alerts Count of active host alerts.\n");
    out.push_str("# TYPE podstat_active_alerts gauge\n");
    let _ = writeln!(out, "podstat_active_alerts {active_count}");

    let degraded = i32::from(frame.health.degraded || active_count > 0);
    out.push_str("# HELP podstat_degraded Host health degradation flag (1 when degraded, 0 when healthy).\n");
    out.push_str("# TYPE podstat_degraded gauge\n");
    let _ = writeln!(out, "podstat_degraded {degraded}");
}

/// Escape Prometheus / OpenMetrics label values (`\`, `"`, and newline).
pub fn escape_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn finite_or_zero(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}
