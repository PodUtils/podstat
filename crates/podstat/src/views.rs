// SPDX-License-Identifier: 0BSD
//! Interactive and JSON telemetry query views (`vnstat` and `sysstat` displays).

use crate::cli::Cli;
use crate::paths::{detect_hostname, now_unix_ms};
use crate::render::{
    period_label, render_metric_rollups_text, render_net_rollups_text, render_net_view_text, render_summary_text,
};
use crate::render_extra::render_live_tick_text;
use crate::render_sys::{render_cpu_view_text, render_health_view_text, render_io_view_text, render_mem_view_text};
use podstat_core::{CounterDeltaTracker, NetDeltaSample, NetRawCounters};
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertState, MetricRollupRow};
use podstat_schema::telemetry::{KmsgEvent, TelemetryFrame};
use podstat_store::{InterfaceSummary, RollupPeriod, Store};
use podstat_sysinfo::LiveHostCollector;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const DEFAULT_ROW_LIMIT: usize = 24;

/// Collect one live `TelemetryFrame` using two samples separated by `delay_ms`.
pub fn collect_live_frame(delay_ms: u64) -> TelemetryFrame {
    let node_id = detect_hostname();
    let mut collector = LiveHostCollector::new();
    let t0 = now_unix_ms();
    let _ = collector.sample(&node_id, 1, t0, &[], &[]);
    if delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
    let t1 = now_unix_ms();
    collector.sample(&node_id, 2, t1, &[], &[])
}

/// Open the SQLite store in read-only mode when the database file exists.
pub fn open_store_if_exists(db_path: &Path) -> Result<Option<Store>, String> {
    if !db_path.exists() {
        return Ok(None);
    }
    Store::open_read_only(db_path).map(Some).map_err(|e| format!("open db {}: {e}", db_path.display()))
}

/// Execute the selected top-level display view when no subcommand was passed.
pub fn run_view(cli: &Cli, db_path: &Path) -> Result<(), String> {
    if cli.live {
        return run_live_view(cli);
    }
    let limit = cli.limit.unwrap_or(DEFAULT_ROW_LIMIT);
    let iface_filter = cli.net.as_deref().filter(|s| !s.is_empty());
    let period = selected_rollup_period(cli);

    if cli.cpu {
        return run_cpu_view(db_path, period, limit, cli.json);
    }
    if cli.io {
        return run_io_view(db_path, period, limit, cli.json);
    }
    if cli.mem {
        return run_mem_view(db_path, period, limit, cli.json);
    }
    if cli.health {
        return run_health_view(db_path, limit, cli.json);
    }
    if let Some(period) = period {
        return run_rollup_view(db_path, period, iface_filter, limit, cli.json);
    }
    if cli.net.is_some() {
        return run_net_view(db_path, iface_filter, limit, cli.json);
    }
    run_summary_view(db_path, cli.json)
}

fn metric_period(period: Option<RollupPeriod>) -> Option<RollupPeriod> {
    period.filter(|p| !matches!(p, RollupPeriod::Year | RollupPeriod::Top))
}

fn selected_rollup_period(cli: &Cli) -> Option<RollupPeriod> {
    if cli.five_min {
        Some(RollupPeriod::FiveMin)
    } else if cli.hourly {
        Some(RollupPeriod::Hour)
    } else if cli.daily {
        Some(RollupPeriod::Day)
    } else if cli.monthly {
        Some(RollupPeriod::Month)
    } else if cli.yearly {
        Some(RollupPeriod::Year)
    } else if cli.top {
        Some(RollupPeriod::Top)
    } else {
        None
    }
}

fn run_summary_view(db_path: &Path, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(250);
    let ifaces: Vec<InterfaceSummary> = match &store {
        Some(st) => st.query_interfaces().unwrap_or_default(),
        None => Vec::new(),
    };
    let latest_canary: Option<CanarySummary> =
        store.as_ref().and_then(|st| st.query_canary_history(1).ok()).and_then(|mut rows| rows.pop());
    let alerts: Vec<AlertState> = store.as_ref().and_then(|st| st.query_alerts().ok()).unwrap_or_default();

    if json_out {
        let doc = json!({
            "db_loaded": store.is_some(),
            "interfaces": ifaces,
            "canary": latest_canary.as_ref().or(frame.canary.as_ref()),
            "alerts": alerts,
            "frame": frame,
        });
        print_json(&doc)
    } else {
        print!("{}", render_summary_text(&frame, &ifaces, latest_canary.as_ref(), &alerts, store.is_some()));
        Ok(())
    }
}

fn run_rollup_view(
    db_path: &Path,
    period: RollupPeriod,
    iface_filter: Option<&str>,
    limit: usize,
    json_out: bool,
) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let net_rows = match &store {
        Some(st) => st.query_net(period, iface_filter, limit).map_err(|e| format!("query net rollups: {e}"))?,
        None => Vec::new(),
    };

    let mut metric_rows = Vec::new();
    if let Some(st) = &store
        && !matches!(period, RollupPeriod::Year | RollupPeriod::Top)
    {
        for series in ["cpu.user", "cpu.steal", "cpu.iowait", "psi.cpu.some", "mem.used_pct"] {
            if let Ok(mut rows) = st.query_metric(period, series, limit.min(8)) {
                metric_rows.append(&mut rows);
            }
        }
    }

    if json_out {
        let doc = json!({
            "period": period_label(period),
            "iface": iface_filter,
            "net": net_rows,
            "metrics": metric_rows,
        });
        print_json(&doc)
    } else {
        print!("{}", render_net_rollups_text(period, &net_rows, iface_filter));
        if !metric_rows.is_empty() {
            println!();
            print!("{}", render_metric_rollups_text(period, &metric_rows));
        }
        Ok(())
    }
}

fn run_net_view(db_path: &Path, iface_filter: Option<&str>, limit: usize, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(250);
    let ifaces = store.as_ref().and_then(|st| st.query_interfaces().ok()).unwrap_or_default();
    let q = |period: RollupPeriod, cap: usize| {
        store.as_ref().and_then(|st| st.query_net(period, iface_filter, cap).ok()).unwrap_or_default()
    };
    let five_m = q(RollupPeriod::FiveMin, limit.min(12));
    let hour = q(RollupPeriod::Hour, limit.min(12));
    let day = q(RollupPeriod::Day, limit.min(14));
    let month = q(RollupPeriod::Month, limit.min(12));
    let top = q(RollupPeriod::Top, limit.min(10));

    if json_out {
        let live_filtered: Vec<_> = frame.net.iter().filter(|n| iface_filter.is_none_or(|f| f == n.name)).collect();
        let doc = json!({
            "iface": iface_filter,
            "interfaces": ifaces,
            "live": live_filtered,
            "five_min": five_m,
            "hourly": hour,
            "daily": day,
            "monthly": month,
            "top": top,
        });
        print_json(&doc)
    } else {
        print!("{}", render_net_view_text(&ifaces, &frame.net, &five_m, &hour, &day, &month, &top, iface_filter));
        Ok(())
    }
}

fn run_cpu_view(db_path: &Path, period: Option<RollupPeriod>, limit: usize, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(250);
    let req_period = metric_period(period);
    let display_period = req_period.unwrap_or(RollupPeriod::FiveMin);
    let mut rollups: Vec<MetricRollupRow> = Vec::new();
    let mut canaries: Vec<CanarySummary> = Vec::new();
    if let Some(st) = &store {
        if let Some(p) = req_period {
            for series in [
                "cpu.user",
                "cpu.sys",
                "cpu.iowait",
                "cpu.steal",
                "cpu.run_delay",
                "psi.cpu.some",
                "psi.mem.some",
                "psi.io.some",
            ] {
                if let Ok(mut rows) = st.query_metric(p, series, limit) {
                    rollups.append(&mut rows);
                }
            }
        } else {
            for prefix in ["cpu.", "psi."] {
                if let Ok(mut rows) = st.query_latest_metrics(prefix) {
                    rollups.append(&mut rows);
                }
            }
        }
        canaries = st.query_canary_history(limit.min(10)).unwrap_or_default();
    }

    if json_out {
        let doc = json!({
            "period": period_label(display_period),
            "cpu": frame.cpu,
            "psi": frame.psi,
            "rollups": rollups,
            "canaries": canaries,
        });
        print_json(&doc)
    } else {
        print!("{}", render_cpu_view_text(&frame, display_period, &rollups, &canaries));
        Ok(())
    }
}

fn run_io_view(db_path: &Path, period: Option<RollupPeriod>, limit: usize, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(250);
    let req_period = metric_period(period);
    let display_period = req_period.unwrap_or(RollupPeriod::FiveMin);
    let rollups = match (&store, req_period) {
        (Some(st), Some(p)) => {
            let mut series_names: BTreeSet<String> =
                st.query_latest_metrics("disk.").unwrap_or_default().into_iter().map(|r| r.series).collect();
            for disk in &frame.disks {
                series_names.insert(format!("disk.{}.await_ms", disk.name));
                series_names.insert(format!("disk.{}.util_pct", disk.name));
            }
            let mut out = Vec::new();
            for series in series_names {
                if let Ok(mut rows) = st.query_metric(p, &series, limit) {
                    out.append(&mut rows);
                }
            }
            out
        }
        (Some(st), None) => st.query_latest_metrics("disk.").unwrap_or_default(),
        (None, _) => Vec::new(),
    };
    let canaries = store.as_ref().and_then(|st| st.query_canary_history(limit.min(10)).ok()).unwrap_or_default();

    if json_out {
        let doc = json!({
            "period": period_label(display_period),
            "disks": frame.disks,
            "mounts": frame.mounts,
            "rollups": rollups,
            "canaries": canaries,
        });
        print_json(&doc)
    } else {
        print!("{}", render_io_view_text(&frame, display_period, &rollups, &canaries));
        Ok(())
    }
}

fn run_mem_view(db_path: &Path, period: Option<RollupPeriod>, limit: usize, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(250);
    let display_period = metric_period(period).unwrap_or(RollupPeriod::FiveMin);
    let rollups = match &store {
        Some(st) => st.query_metric(display_period, "mem.used_pct", limit).unwrap_or_default(),
        None => Vec::new(),
    };
    if json_out {
        print_json(&json!({
            "period": period_label(display_period),
            "mem": frame.mem,
            "rollups": rollups,
        }))
    } else {
        print!("{}", render_mem_view_text(&frame, display_period, &rollups));
        Ok(())
    }
}

fn run_health_view(db_path: &Path, limit: usize, json_out: bool) -> Result<(), String> {
    let store = open_store_if_exists(db_path)?;
    let frame = collect_live_frame(100);
    let mut counts: BTreeMap<String, u64> = frame.health.counts.clone();
    let mut last_ts: BTreeMap<String, i64> = frame.health.last_ts_s.clone();
    let mut events: Vec<KmsgEvent> = frame.health.recent_events.clone();
    let mut alerts: Vec<AlertState> = frame.health.active_alerts.clone();

    if let Some(st) = &store {
        if let Ok((db_counts, db_last)) = st.query_kmsg_counts() {
            for (k, v) in db_counts {
                let entry = counts.entry(k).or_insert(0);
                if v > *entry {
                    *entry = v;
                }
            }
            for (k, ts) in db_last {
                last_ts.entry(k).and_modify(|cur| *cur = (*cur).max(ts)).or_insert(ts);
            }
        }
        if let Ok(db_events) = st.query_kmsg_events(limit)
            && !db_events.is_empty()
        {
            events = db_events;
        }
        if let Ok(db_alerts) = st.query_alerts() {
            alerts = db_alerts;
        }
    }

    if json_out {
        let doc = json!({
            "kmsg_available": frame.health.kmsg_available,
            "kmsg_note": frame.health.kmsg_note,
            "counts": counts,
            "last_ts_s": last_ts,
            "recent_events": events,
            "alerts": alerts,
            "degraded": frame.health.degraded || alerts.iter().any(|a| a.active),
        });
        print_json(&doc)
    } else {
        print!("{}", render_health_view_text(&frame, &counts, &last_ts, &events, &alerts));
        Ok(())
    }
}

fn run_live_view(cli: &Cli) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("init async runtime failed: {e}"))?;
    rt.block_on(run_live_loop(cli.limit, cli.net.as_deref().filter(|s| !s.is_empty()), cli.json))
}

async fn run_live_loop(max_ticks: Option<usize>, iface_filter: Option<&str>, json_out: bool) -> Result<(), String> {
    let node_id = detect_hostname();
    let boot_time_s = podstat_sysinfo::cpu::read_proc_stat().ok().map(|s| s.btime);
    let mut collector = LiveHostCollector::new();
    let mut tracker = CounterDeltaTracker::new();
    let include = iface_filter.map(|f| vec![f.to_string()]).unwrap_or_default();

    let base_ts = now_unix_ms();
    let base_frame = collector.sample(&node_id, 0, base_ts, &include, &[]);
    for iface in &base_frame.net {
        let raw = raw_from_sample(iface);
        let _ = tracker.update("live", base_ts, boot_time_s, &raw, None);
    }

    let mut tick: usize = 0;
    let mut stdout = std::io::stdout();
    loop {
        if max_ticks.is_some_and(|m| tick >= m) {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
            res = tokio::signal::ctrl_c() => {
                if res.is_ok() {
                    break;
                }
            }
        }
        tick += 1;
        let ts_ms = now_unix_ms();
        let mut frame = collector.sample(&node_id, tick as u64, ts_ms, &include, &[]);
        let mut deltas: Vec<NetDeltaSample> = Vec::with_capacity(frame.net.len());
        for iface in &mut frame.net {
            let raw = raw_from_sample(iface);
            if let Some(d) = tracker.update("live", ts_ms, boot_time_s, &raw, None) {
                iface.rx_bps = d.rx_bps;
                iface.tx_bps = d.tx_bps;
                iface.rx_pps = d.rx_pps;
                iface.tx_pps = d.tx_pps;
                deltas.push(d);
            }
        }
        let write_res = if json_out {
            let line = serde_json::to_string(&frame).map_err(|e| format!("serialize live frame: {e}"))?;
            writeln!(stdout, "{line}").and_then(|()| stdout.flush())
        } else {
            let line = render_live_tick_text(tick, &frame, &deltas);
            stdout.write_all(line.as_bytes()).and_then(|()| stdout.flush())
        };
        if let Err(err) = write_res {
            if err.kind() == std::io::ErrorKind::BrokenPipe {
                break;
            }
            return Err(format!("write live output: {err}"));
        }
    }
    Ok(())
}

fn raw_from_sample(s: &podstat_schema::telemetry::NetInterfaceSample) -> NetRawCounters {
    NetRawCounters {
        ifindex: s.ifindex,
        name: s.name.clone(),
        rx_bytes: s.rx_bytes,
        tx_bytes: s.tx_bytes,
        rx_packets: s.rx_packets,
        tx_packets: s.tx_packets,
        rx_drops: s.rx_drops,
        tx_drops: s.tx_drops,
        rx_errors: s.rx_errors,
        tx_errors: s.tx_errors,
    }
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(val).map_err(|e| format!("json serialize: {e}"))?;
    println!("{text}");
    Ok(())
}
