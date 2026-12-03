// SPDX-License-Identifier: 0BSD
//! Terminal renderers for `info`, `bench`, `alerts`, `run`, `import-vnstat`, and live ticks.

use crate::paths::format_utc_ts;
use crate::render::{format_bits_rate, format_uptime, severity_label};
use podstat_core::{NetDeltaSample, format_bytes};
use podstat_schema::bench::BenchReportV1;
use podstat_schema::hostinfo::HostInfoV1;
use podstat_schema::prober::{AlertState, DualClockVerdict, ProbeReportV1};
use podstat_schema::telemetry::TelemetryFrame;
use podstat_store::ImportReport;
use std::fmt::Write as _;
use std::path::Path;

/// Render structured host inventory (`podstat info`).
pub fn render_info_text(info: &HostInfoV1) -> String {
    let mut out = String::with_capacity(2_048);
    let _ = writeln!(
        out,
        "Host: {}  OS: {}  Kernel: {}  Arch: {}  Uptime: {}",
        info.hostname,
        info.os,
        info.kernel,
        info.arch,
        format_uptime(info.uptime_s)
    );
    let _ = writeln!(out, "Tier: {} (score {})", info.tier.class, info.tier.score);

    out.push_str("\nCPU\n");
    let _ = writeln!(
        out,
        "  {} ({})  cores: {} physical / {} logical",
        info.cpu.model, info.cpu.vendor, info.cpu.physical_cores, info.cpu.logical_cores
    );
    let _ = writeln!(
        out,
        "  virtualization: {}  hypervisor: {}  kvm: {}",
        info.cpu.virtualization,
        info.cpu.hypervisor_vendor.as_deref().unwrap_or("-"),
        info.cpu.kvm_available
    );
    if !info.cpu.caches.is_empty() {
        let cache_str: Vec<String> =
            info.cpu.caches.iter().map(|c| format!("L{} {} {} KiB", c.level, c.kind, c.size_kb)).collect();
        let _ = writeln!(out, "  caches: {}", cache_str.join(", "));
    }

    out.push_str("\nMemory\n");
    let _ = writeln!(
        out,
        "  RAM: {} MiB  Swap: {} MiB  zswap: {} ({})",
        info.memory.total_mib,
        info.memory.swap_mib,
        info.memory.zswap_enabled,
        info.memory.zswap_compressor.as_deref().unwrap_or("-")
    );

    out.push_str("\nStorage\n");
    if info.storage.is_empty() {
        out.push_str("  no block devices detected\n");
    } else {
        let _ =
            writeln!(out, "  {:<12} {:>10} {:<8} {:<5} {:<5} {:<16}", "DEVICE", "SIZE", "BUS", "ROT", "TRIM", "MOUNT");
        for d in &info.storage {
            let _ = writeln!(
                out,
                "  {:<12} {:>10} {:<8} {:<5} {:<5} {:<16}",
                d.name,
                format_bytes(d.size_bytes),
                d.transport,
                if d.rotational { "hdd" } else { "ssd" },
                if d.trim_supported { "yes" } else { "no" },
                d.mountpoint.as_deref().unwrap_or("-"),
            );
        }
    }

    out.push_str("\nNetwork\n");
    let _ = writeln!(
        out,
        "  IPv4: {} (gw {})  IPv6: {} (mode {}, gw {})",
        info.network.ipv4_capable,
        info.network.default_route_v4.as_deref().unwrap_or("-"),
        info.network.ipv6_capable,
        info.network.ipv6_mode,
        info.network.default_route_v6.as_deref().unwrap_or("-"),
    );
    for iface in &info.network.interfaces {
        let speed = iface.link_speed_mbps.map_or_else(|| "-".to_string(), |s| format!("{s} Mbps"));
        let _ = writeln!(
            out,
            "  {:<12} state={:<8} mtu={:<5} speed={:<10} v4=[{}] v6=[{}]",
            iface.name,
            iface.oper_state,
            iface.mtu,
            speed,
            iface.ipv4_addrs.join(","),
            iface.ipv6_addrs.join(",")
        );
    }

    out.push_str("\nRuntimes\n");
    let _ = writeln!(
        out,
        "  docker={} podman={} incus={} podvm={} systemd={}",
        info.runtimes.docker, info.runtimes.podman, info.runtimes.incus, info.runtimes.podvm, info.runtimes.systemd
    );
    out
}

/// Render benchmark and noisy-neighbor diagnostic results (`podstat bench`).
pub fn render_bench_text(report: &BenchReportV1, saved_baseline: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "podstat bench  mode={}  time={}",
        report.mode,
        format_utc_ts(report.ts_ms.div_euclid(1_000), None)
    );
    let _ = writeln!(
        out,
        "  CPU single: {:.0} ops/s  wall={:.2}ms  cpu={:.2}ms  cpu/wall={:.3}  sched_wait={:.2}ms  regime={}",
        report.cpu_single.ops_per_sec,
        report.cpu_single.wall_ms,
        report.cpu_single.thread_cpu_ms,
        report.cpu_single.cpu_wall_ratio,
        report.cpu_single.sched_wait_ms,
        report.cpu_single.regime,
    );
    if let Some(m) = &report.cpu_multi {
        let _ = writeln!(
            out,
            "  CPU multi ({} threads): {:.0} ops/s  scaling={:.2}x",
            m.threads, m.aggregate_ops_per_sec, m.scaling_ratio
        );
    }
    if let Some(mem) = &report.memory {
        let _ = writeln!(
            out,
            "  Memory latency ({}, thp={}): p50={:.1}ns  p95={:.1}ns  p99={:.1}ns  max={:.1}ns  spread={:.2}x",
            format_bytes(mem.working_set_bytes as u64),
            mem.thp_mode,
            mem.p50_ns,
            mem.p95_ns,
            mem.p99_ns,
            mem.max_ns,
            mem.spread_p95_p50,
        );
    }
    if let Some(fs) = &report.fsync {
        let _ = writeln!(
            out,
            "  Storage fsync ({}, direct={}): p50={:.2}ms  p95={:.2}ms  max={:.2}ms",
            fs.path, fs.direct_io, fs.p50_ms, fs.p95_ms, fs.max_ms
        );
        if let Some(warn) = &fs.fs_warning {
            let _ = writeln!(out, "  fsync warning: {warn}");
        }
    }
    if let Some(cmp) = &report.baseline_comparison {
        let _ = writeln!(out, "  Baseline comparison: ratio={:.2}  degraded={}", cmp.canary_ratio, cmp.degraded);
        for reason in &cmp.reasons {
            let _ = writeln!(out, "    - {reason}");
        }
    }
    if saved_baseline {
        out.push_str("  Baseline saved to database.\n");
    }
    out
}

/// Render persisted alerts (`podstat alerts`).
pub fn render_alerts_text(alerts: &[AlertState]) -> String {
    let mut out = String::new();
    if alerts.is_empty() {
        out.push_str("No alerts recorded.\n");
        return out;
    }
    let _ = writeln!(out, "{:<8} {:<6} {:<28} {:<20} MESSAGE", "STATE", "SEV", "KEY", "CHANGED");
    for a in alerts {
        let state = if a.active { "OPEN" } else { "CLOSED" };
        let _ = writeln!(
            out,
            "{:<8} {:<6} {:<28} {:<20} {}",
            state,
            severity_label(a.severity),
            a.key,
            format_utc_ts(a.last_change_s, None),
            a.message,
        );
    }
    out
}

/// Render outside probe cycle output (`podstat run`).
pub fn render_probe_report_text(report: &ProbeReportV1) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "podstat run  vantage={}  time={}  ok={}",
        report.vantage,
        format_utc_ts(report.ts_s, None),
        report.ok
    );
    for p in &report.probes {
        let status = if p.ok { "OK" } else { "FAIL" };
        let extra = p.error.as_deref().map_or_else(String::new, |e| format!(" error={e}"));
        let _ = writeln!(out, "  probe [{}] {}:{} rtt={}ms{}", status, p.kind, p.target, p.rtt_ms, extra);
    }
    for h in &report.heartbeats {
        let verdict = match &h.verdict {
            DualClockVerdict::Ok => "ok".to_string(),
            DualClockVerdict::Stalled { key, age_s, threshold_s } => {
                format!("stalled({key}: {age_s}s>{threshold_s}s)")
            }
            DualClockVerdict::Silent { silent_s, dead_after_s } => {
                format!("silent({silent_s}s>{dead_after_s}s)")
            }
        };
        let _ = writeln!(
            out,
            "  heartbeat {} verdict={} silent={}s/{}s rtt={}ms",
            h.node, verdict, h.silent_s, h.dead_after_s, h.rtt_ms
        );
    }
    for d in &report.disagreements {
        let _ = writeln!(
            out,
            "  disagreement {} ok=[{}] fail=[{}]",
            d.target,
            d.ok_vantages.join(","),
            d.failed_vantages.join(",")
        );
    }
    for t in &report.transitions {
        let _ = writeln!(out, "  transition {}", t.summary);
    }
    for err in &report.sink_errors {
        let _ = writeln!(out, "  sink_error {err}");
    }
    out
}

/// Render `vnstat` import summary (`podstat import-vnstat`).
pub fn render_import_text(report: &ImportReport, source: &Path) -> String {
    format!(
        "Imported vnstat database {}: interfaces={} 5m={} hour={} day={} month={} year={} top={}\n",
        source.display(),
        report.interfaces,
        report.fiveminute,
        report.hour,
        report.day,
        report.month,
        report.year,
        report.top,
    )
}

/// Render one live tick line for `podstat -l`.
pub fn render_live_tick_text(tick: usize, frame: &TelemetryFrame, deltas: &[NetDeltaSample]) -> String {
    let mut out = String::new();
    let ts = format_utc_ts(frame.ts_ms.div_euclid(1_000), None);
    let cpu_part = frame.cpu.as_ref().map_or_else(
        || "cpu=n/a".to_string(),
        |c| {
            format!(
                "cpu u={:4.1}% s={:4.1}% io={:4.1}% st={:4.1}%",
                c.user_pct, c.system_pct, c.iowait_pct, c.steal_pct
            )
        },
    );
    let psi_part = frame
        .psi
        .as_ref()
        .and_then(|p| p.cpu.as_ref())
        .map_or_else(String::new, |m| format!(" psi_cpu={:.2}%", m.some_avg10));

    let rx_bps: f64 = deltas.iter().map(|d| d.rx_bps).sum();
    let tx_bps: f64 = deltas.iter().map(|d| d.tx_bps).sum();
    let rx_pps: f64 = deltas.iter().map(|d| d.rx_pps).sum();
    let tx_pps: f64 = deltas.iter().map(|d| d.tx_pps).sum();

    let _ = writeln!(
        out,
        "[{tick:04}] {ts}  rx {:>11} ({:>6.0} pps)  tx {:>11} ({:>6.0} pps)  {cpu_part}{psi_part}",
        format_bits_rate(rx_bps),
        rx_pps,
        format_bits_rate(tx_bps),
        tx_pps
    );
    out
}
