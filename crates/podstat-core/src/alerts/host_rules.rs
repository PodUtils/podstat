// SPDX-License-Identifier: 0BSD
//! Host telemetry threshold configuration and alert rule evaluation.

use super::{AlertEngine, AlertPolicy};
use podstat_schema::prober::{AlertSeverity, AlertTransition};
use podstat_schema::telemetry::{KmsgKind, TelemetryFrame};
use serde::{Deserialize, Serialize};

/// Sliding window in seconds for active kernel stall alerts.
const KERNEL_EVENT_WINDOW_S: i64 = 900;

/// Configurable thresholds for host telemetry alert evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostThresholdConfig {
    pub steal_warn_pct: f64,
    pub steal_crit_pct: f64,
    pub psi_cpu_some_10_warn: f64,
    pub psi_mem_some_10_warn: f64,
    pub psi_io_some_10_warn: f64,
    pub run_delay_warn_ms_per_s: f64,
    pub canary_min_ratio: f64,
    pub canary_max_mem_spread: f64,
    pub hrtimer_stall_min_ns: u64,
    pub fsync_p50_warn_ms: f64,
    pub disk_min_avail_pct: f64,
    pub monthly_quota_bytes: Option<u64>,
    pub monthly_quota_warn_pct: f64,
    pub monthly_quota_crit_pct: f64,
    pub policy: AlertPolicy,
    pub kernel_policy: AlertPolicy,
}

impl Default for HostThresholdConfig {
    fn default() -> Self {
        Self {
            steal_warn_pct: 10.0,
            steal_crit_pct: 25.0,
            psi_cpu_some_10_warn: 20.0,
            psi_mem_some_10_warn: 15.0,
            psi_io_some_10_warn: 20.0,
            run_delay_warn_ms_per_s: 50.0,
            canary_min_ratio: 0.70,
            canary_max_mem_spread: 2.5,
            hrtimer_stall_min_ns: 2_000_000,
            fsync_p50_warn_ms: 25.0,
            disk_min_avail_pct: 10.0,
            monthly_quota_bytes: None,
            monthly_quota_warn_pct: 80.0,
            monthly_quota_crit_pct: 95.0,
            policy: AlertPolicy::default(),
            kernel_policy: AlertPolicy { open_after_failures: 1, close_after_ok: 1 },
        }
    }
}

/// Evaluates all host telemetry threshold rules against one `TelemetryFrame`.
pub fn evaluate_host_alerts(
    frame: &TelemetryFrame,
    monthly_bytes: u64,
    cfg: &HostThresholdConfig,
    engine: &mut AlertEngine,
    now_s: i64,
) -> Vec<AlertTransition> {
    let mut out = Vec::new();
    eval_cpu_and_psi(frame, cfg, engine, now_s, &mut out);
    eval_canary_and_kernel(frame, cfg, engine, now_s, &mut out);
    eval_mounts_and_quota(frame, monthly_bytes, cfg, engine, now_s, &mut out);
    out
}

fn eval_cpu_and_psi(
    frame: &TelemetryFrame,
    cfg: &HostThresholdConfig,
    engine: &mut AlertEngine,
    now_s: i64,
    out: &mut Vec<AlertTransition>,
) {
    if let Some(cpu) = &frame.cpu {
        let steal_bad = cpu.steal_pct >= cfg.steal_warn_pct;
        let steal_sev = if cpu.steal_pct >= cfg.steal_crit_pct { AlertSeverity::Critical } else { AlertSeverity::Warn };
        let msg = format!("cpu steal {:.1}% (warn {:.1}%)", cpu.steal_pct, cfg.steal_warn_pct);
        if let Some(t) = engine.record("host.cpu.steal", !steal_bad, steal_sev, &msg, now_s, &cfg.policy) {
            out.push(t);
        }

        let delay_bad = cpu.run_delay_ms_per_s >= cfg.run_delay_warn_ms_per_s;
        let delay_msg =
            format!("cpu run_delay {:.1} ms/s (warn {:.1})", cpu.run_delay_ms_per_s, cfg.run_delay_warn_ms_per_s);
        if let Some(t) =
            engine.record("host.cpu.run_delay", !delay_bad, AlertSeverity::Warn, &delay_msg, now_s, &cfg.policy)
        {
            out.push(t);
        }
    }

    if let Some(psi) = &frame.psi {
        if let Some(m) = &psi.cpu {
            let bad = m.some_avg10 >= cfg.psi_cpu_some_10_warn;
            let msg = format!("psi cpu some avg10 {:.1}%", m.some_avg10);
            if let Some(t) = engine.record("host.psi.cpu", !bad, AlertSeverity::Warn, &msg, now_s, &cfg.policy) {
                out.push(t);
            }
        }
        if let Some(m) = &psi.memory {
            let bad = m.some_avg10 >= cfg.psi_mem_some_10_warn;
            let msg = format!("psi memory some avg10 {:.1}%", m.some_avg10);
            if let Some(t) = engine.record("host.psi.memory", !bad, AlertSeverity::Warn, &msg, now_s, &cfg.policy) {
                out.push(t);
            }
        }
        if let Some(m) = &psi.io {
            let bad = m.some_avg10 >= cfg.psi_io_some_10_warn;
            let msg = format!("psi io some avg10 {:.1}%", m.some_avg10);
            if let Some(t) = engine.record("host.psi.io", !bad, AlertSeverity::Warn, &msg, now_s, &cfg.policy) {
                out.push(t);
            }
        }
    }
}

fn eval_canary_and_kernel(
    frame: &TelemetryFrame,
    cfg: &HostThresholdConfig,
    engine: &mut AlertEngine,
    now_s: i64,
    out: &mut Vec<AlertTransition>,
) {
    if let Some(canary) = &frame.canary {
        let ratio_bad = canary.canary_ratio < cfg.canary_min_ratio;
        let spread_bad = canary.mem_spread.is_some_and(|s| s > cfg.canary_max_mem_spread);
        let bad = canary.degraded || ratio_bad || spread_bad;
        let sev = if canary.canary_ratio < cfg.canary_min_ratio * 0.7 {
            AlertSeverity::Critical
        } else {
            AlertSeverity::Warn
        };
        let spread_text = match canary.mem_spread {
            Some(s) => format!("{s:.2}x"),
            None => "-".to_string(),
        };
        let msg = format!(
            "canary ratio {:.2} (min {:.2}) mem_spread {spread_text}",
            canary.canary_ratio, cfg.canary_min_ratio
        );
        if let Some(t) = engine.record("host.canary.regression", !bad, sev, &msg, now_s, &cfg.policy) {
            out.push(t);
        }

        if let Some(fsync_ms) = canary.fsync_p50_ms {
            let fsync_bad = fsync_ms >= cfg.fsync_p50_warn_ms;
            let fmsg = format!("storage fsync p50 {fsync_ms:.2} ms (warn {:.2} ms)", cfg.fsync_p50_warn_ms);
            if let Some(t) =
                engine.record("host.storage.fsync", !fsync_bad, AlertSeverity::Warn, &fmsg, now_s, &cfg.policy)
            {
                out.push(t);
            }
        }
    }

    let soft_lockup = frame
        .health
        .recent_events
        .iter()
        .any(|ev| ev.kind == KmsgKind::SoftLockup && now_s.saturating_sub(ev.ts_unix_s) <= KERNEL_EVENT_WINDOW_S);
    if let Some(t) = engine.record(
        "host.kernel.soft_lockup",
        !soft_lockup,
        AlertSeverity::Critical,
        if soft_lockup { "kernel soft lockup detected" } else { "no kernel soft lockup" },
        now_s,
        &cfg.kernel_policy,
    ) {
        out.push(t);
    }

    let hrtimer_stall = frame.health.recent_events.iter().any(|ev| {
        ev.kind == KmsgKind::HrtimerStall
            && now_s.saturating_sub(ev.ts_unix_s) <= KERNEL_EVENT_WINDOW_S
            && ev.duration_ns.unwrap_or(0) >= cfg.hrtimer_stall_min_ns
    });
    if let Some(t) = engine.record(
        "host.kernel.hrtimer_stall",
        !hrtimer_stall,
        AlertSeverity::Critical,
        if hrtimer_stall { "kernel multi-ms hrtimer stall detected" } else { "no kernel hrtimer stall" },
        now_s,
        &cfg.kernel_policy,
    ) {
        out.push(t);
    }
}

fn eval_mounts_and_quota(
    frame: &TelemetryFrame,
    monthly_bytes: u64,
    cfg: &HostThresholdConfig,
    engine: &mut AlertEngine,
    now_s: i64,
    out: &mut Vec<AlertTransition>,
) {
    for mount in &frame.mounts {
        if mount.total_bytes == 0 {
            continue;
        }
        let avail_pct = (mount.avail_bytes as f64 / mount.total_bytes as f64) * 100.0;
        let bad = avail_pct < cfg.disk_min_avail_pct;
        let sev = if avail_pct < cfg.disk_min_avail_pct * 0.5 { AlertSeverity::Critical } else { AlertSeverity::Warn };
        let key = format!("host.disk.space:{}", mount.mountpoint);
        let msg =
            format!("mount {} available {avail_pct:.1}% (floor {:.1}%)", mount.mountpoint, cfg.disk_min_avail_pct);
        if let Some(t) = engine.record(&key, !bad, sev, &msg, now_s, &cfg.policy) {
            out.push(t);
        }
    }

    if let Some(quota) = cfg.monthly_quota_bytes
        && quota > 0
    {
        let used_pct = (monthly_bytes as f64 / quota as f64) * 100.0;
        let bad = used_pct >= cfg.monthly_quota_warn_pct;
        let sev = if used_pct >= cfg.monthly_quota_crit_pct { AlertSeverity::Critical } else { AlertSeverity::Warn };
        let msg = format!("monthly network usage {used_pct:.1}% ({monthly_bytes}/{quota} bytes)");
        if let Some(t) = engine.record("host.net.monthly_quota", !bad, sev, &msg, now_s, &cfg.policy) {
            out.push(t);
        }
    }
}
