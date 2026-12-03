// SPDX-License-Identifier: 0BSD
//! Low-footprint background telemetry collector, rollup writer, and heartbeat emitter.

use crate::cli::DaemonArgs;
use crate::control::{ControlHandle, ControlState};
use crate::daemon_flush::{
    FlushCounts, HeartbeatSink, NetAccum, accumulate_metrics, accumulate_net, checkpoint_store, flush_rollups,
};
use crate::paths::{DaemonConfig, now_unix_ms, now_unix_s};
use podstat_bench::{BenchOptions, CanaryBaseline, IdleCanaryGate, run_bench, to_summary};
use podstat_core::{
    AlertEngine, CounterDeltaTracker, HostThresholdConfig, SmallRing, TelemetrySink, evaluate_host_alerts,
};
use podstat_schema::prober::{AlertSeverity, AlertState};
use podstat_schema::telemetry::TelemetryFrame;
use podstat_store::{Store, floor_5m};
use podstat_sysinfo::LiveHostCollector;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Significant persisted alert fields that trigger immediate SQLite writes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AlertPersistKey {
    active: bool,
    severity: AlertSeverity,
    consecutive_failures: u32,
    active_ok: u32,
    opened_at_s: Option<i64>,
    last_change_s: i64,
    external_ref: Option<String>,
}

impl AlertPersistKey {
    fn from_state(s: &AlertState) -> Self {
        Self {
            active: s.active,
            severity: s.severity,
            consecutive_failures: s.consecutive_failures,
            active_ok: if s.active { s.consecutive_ok } else { 0 },
            opened_at_s: s.opened_at_s,
            last_change_s: s.last_change_s,
            external_ref: s.external_ref.clone(),
        }
    }
}

struct DaemonRuntime {
    cfg: DaemonConfig,
    node_id: String,
    thresholds: HostThresholdConfig,
    store: Store,
    collector: LiveHostCollector,
    delta_tracker: CounterDeltaTracker,
    alert_engine: AlertEngine,
    persisted_alert_keys: BTreeMap<String, AlertPersistKey>,
    canary_gate: IdleCanaryGate,
    boot_time_s: Option<i64>,
    net_accums: BTreeMap<String, NetAccum>,
    metric_rings: BTreeMap<String, SmallRing>,
    seen_kmsg: HashSet<(u64, i64)>,
    sinks: Vec<Box<dyn TelemetrySink>>,
    seq: u64,
    active_5m_bucket: i64,
    last_flush_mono: Instant,
    last_ckpt_mono: Instant,
    latest_frame: Option<TelemetryFrame>,
    control_state: Arc<Mutex<ControlState>>,
    control_handle: Option<ControlHandle>,
}

/// Run `podstat daemon` (continuous loop or `--once` single cycle).
pub fn run_daemon(db_path: &Path, args: &DaemonArgs, json_out: bool) -> Result<(), String> {
    let cfg = DaemonConfig::load_with_args(args)?;
    let node_id = cfg.effective_node_id();
    let thresholds = cfg.effective_thresholds();
    let store = Store::open(db_path).map_err(|e| format!("open db {}: {e}", db_path.display()))?;

    let persisted_alerts: BTreeMap<String, AlertState> = store
        .query_alerts()
        .map_err(|e| format!("load alerts: {e}"))?
        .into_iter()
        .map(|a| (a.key.clone(), a))
        .collect();
    let persisted_alert_keys: BTreeMap<String, AlertPersistKey> =
        persisted_alerts.iter().map(|(k, v)| (k.clone(), AlertPersistKey::from_state(v))).collect();

    let stop_flag = Arc::new(AtomicBool::new(false));
    let control_state = Arc::new(Mutex::new(ControlState::new(node_id.clone(), Arc::clone(&stop_flag))));
    if let Ok(mut guard) = control_state.lock() {
        guard.alerts = persisted_alerts.values().cloned().collect();
    }

    let control_handle = match &cfg.control_socket {
        Some(sock_path) => Some(ControlHandle::start(sock_path, Arc::clone(&control_state))?),
        None => None,
    };

    let now_s = now_unix_s();
    let now_mono = Instant::now();
    let boot_time_s = podstat_sysinfo::cpu::read_proc_stat().ok().map(|s| s.btime);
    let mut rt = DaemonRuntime {
        canary_gate: IdleCanaryGate::new(cfg.canary.clone()),
        cfg,
        node_id,
        thresholds,
        store,
        collector: LiveHostCollector::new(),
        delta_tracker: CounterDeltaTracker::new(),
        alert_engine: AlertEngine::from_states(persisted_alerts),
        persisted_alert_keys,
        boot_time_s,
        net_accums: BTreeMap::new(),
        metric_rings: BTreeMap::new(),
        seen_kmsg: HashSet::new(),
        sinks: Vec::new(),
        seq: 0,
        active_5m_bucket: floor_5m(now_s),
        last_flush_mono: now_mono,
        last_ckpt_mono: now_mono,
        latest_frame: None,
        control_state,
        control_handle,
    };

    if let Some(hb_path) = rt.cfg.heartbeat_out.clone() {
        rt.register_sink(Box::new(HeartbeatSink {
            node_id: rt.node_id.clone(),
            out_path: hb_path,
            progress_file: rt.cfg.progress_file.clone(),
        }));
    }

    if args.once {
        return run_once(&mut rt, db_path, json_out);
    }

    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("init async runtime failed: {e}"))?;
    tokio_rt.block_on(run_loop(&mut rt, &stop_flag))
}

fn run_once(rt: &mut DaemonRuntime, db_path: &Path, json_out: bool) -> Result<(), String> {
    let _ = rt.tick(false)?;
    std::thread::sleep(Duration::from_millis(200));
    let frame = rt.tick(true)?;
    let now_s = frame.ts_ms.div_euclid(1_000);
    let flushed = rt.flush(floor_5m(now_s), now_s)?;
    checkpoint_store(&mut rt.store)?;

    if json_out {
        let out = json!({
            "ok": true,
            "db": db_path.display().to_string(),
            "node_id": rt.node_id,
            "seq": frame.seq,
            "ts_ms": frame.ts_ms,
            "flushed_net": flushed.net_rows,
            "flushed_metrics": flushed.metric_series,
            "active_alerts": frame.health.active_alerts.len(),
            "degraded": frame.health.degraded,
        });
        println!("{}", serde_json::to_string_pretty(&out).map_err(|e| format!("json serialize: {e}"))?);
    }
    Ok(())
}

async fn run_loop(rt: &mut DaemonRuntime, stop_flag: &Arc<AtomicBool>) -> Result<(), String> {
    let interval = Duration::from_secs(rt.cfg.interval_s.max(1));
    let flush_span = Duration::from_secs(rt.cfg.flush_interval_s);
    let ckpt_span = Duration::from_secs(rt.cfg.checkpoint_interval_s);
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    // Prime counter baselines so tick 1 computes real CPU and disk deltas.
    let _ = rt.tick(false)?;
    let warmup = Duration::from_millis(200).min(interval);
    #[cfg(unix)]
    let stopped_early = wait_or_stop(warmup, stop_flag, sigterm.as_mut()).await;
    #[cfg(not(unix))]
    let stopped_early = wait_or_stop(warmup, stop_flag).await;
    if stopped_early {
        return Ok(());
    }

    while !stop_flag.load(Ordering::Relaxed) {
        let frame = rt.tick(true)?;
        let now_s = frame.ts_ms.div_euclid(1_000);
        let now_mono = Instant::now();
        let current_bucket = floor_5m(now_s);

        let crossed_bucket = current_bucket != rt.active_5m_bucket;
        let flush_due = now_mono.saturating_duration_since(rt.last_flush_mono) >= flush_span;
        if crossed_bucket || flush_due {
            let flush_bucket = if crossed_bucket { rt.active_5m_bucket } else { current_bucket };
            rt.flush(flush_bucket, now_s)?;
            rt.active_5m_bucket = current_bucket;
            rt.last_flush_mono = now_mono;
        }

        let ckpt_due = now_mono.saturating_duration_since(rt.last_ckpt_mono) >= ckpt_span;
        if ckpt_due {
            checkpoint_store(&mut rt.store)?;
            rt.last_ckpt_mono = now_mono;
        }

        #[cfg(unix)]
        let should_stop = wait_or_stop(interval, stop_flag, sigterm.as_mut()).await;
        #[cfg(not(unix))]
        let should_stop = wait_or_stop(interval, stop_flag).await;
        if should_stop {
            break;
        }
    }

    let final_ts = rt.latest_frame.as_ref().map_or_else(now_unix_s, |f| f.ts_ms.div_euclid(1_000));
    rt.flush(floor_5m(final_ts), final_ts)?;
    checkpoint_store(&mut rt.store)?;
    Ok(())
}

#[cfg(unix)]
async fn wait_or_stop(
    interval: Duration,
    stop_flag: &Arc<AtomicBool>,
    mut sigterm: Option<&mut tokio::signal::unix::Signal>,
) -> bool {
    let deadline = tokio::time::Instant::now() + interval;
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let step = (deadline - now).min(Duration::from_millis(250));
        let signaled = tokio::select! {
            () = tokio::time::sleep(step) => false,
            res = tokio::signal::ctrl_c() => res.is_ok(),
            _ = async {
                if let Some(s) = sigterm.as_deref_mut() {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => true,
        };
        if signaled {
            stop_flag.store(true, Ordering::SeqCst);
            return true;
        }
    }
}

#[cfg(not(unix))]
async fn wait_or_stop(interval: Duration, stop_flag: &Arc<AtomicBool>) -> bool {
    let deadline = tokio::time::Instant::now() + interval;
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let step = (deadline - now).min(Duration::from_millis(250));
        let signaled = tokio::select! {
            () = tokio::time::sleep(step) => false,
            res = tokio::signal::ctrl_c() => res.is_ok(),
        };
        if signaled {
            stop_flag.store(true, Ordering::SeqCst);
            return true;
        }
    }
}

impl DaemonRuntime {
    fn register_sink(&mut self, sink: Box<dyn TelemetrySink>) {
        self.sinks.push(sink);
    }

    fn dispatch_sinks(&mut self, frame: &TelemetryFrame) -> Result<(), String> {
        for sink in &mut self.sinks {
            sink.emit(frame).map_err(|e| format!("sink {}: {e}", sink.name()))?;
        }
        Ok(())
    }

    fn tick(&mut self, emit_outputs: bool) -> Result<TelemetryFrame, String> {
        self.seq = self.seq.saturating_add(1);
        let ts_ms = now_unix_ms();
        let now_s = ts_ms.div_euclid(1_000);

        let mut frame =
            self.collector.sample(&self.node_id, self.seq, ts_ms, &self.cfg.include_ifaces, &self.cfg.exclude_ifaces);

        self.persist_new_kmsg(&frame)?;
        accumulate_net(&mut self.delta_tracker, &mut self.net_accums, self.boot_time_s, &frame, ts_ms);

        if emit_outputs {
            accumulate_metrics(&mut self.metric_rings, &frame);
            self.maybe_run_canary(&mut frame, now_s)?;
            self.evaluate_alerts(&mut frame, now_s)?;
            self.dispatch_sinks(&frame)?;
            self.update_control(&frame);
        }

        self.latest_frame = Some(frame.clone());
        Ok(frame)
    }

    fn persist_new_kmsg(&mut self, frame: &TelemetryFrame) -> Result<(), String> {
        for ev in &frame.health.recent_events {
            if self.seen_kmsg.insert((ev.seq, ev.ts_unix_s)) {
                self.store.record_kmsg_event(ev).map_err(|e| format!("record kmsg event: {e}"))?;
            }
        }
        if self.seen_kmsg.len() > 256 {
            self.seen_kmsg = frame.health.recent_events.iter().map(|ev| (ev.seq, ev.ts_unix_s)).collect();
        }
        Ok(())
    }

    fn maybe_run_canary(&mut self, frame: &mut TelemetryFrame, now_s: i64) -> Result<(), String> {
        let host_cpu_pct = frame.cpu.as_ref().map_or(0.0, |c| (100.0 - c.idle_pct).clamp(0.0, 100.0));
        if !self.canary_gate.should_run(now_s, host_cpu_pct) {
            return Ok(());
        }
        let stored = self.store.load_baseline().map_err(|e| format!("load canary baseline: {e}"))?;
        let baseline = stored.as_ref().map(|b| CanaryBaseline {
            ops_per_sec: b.ops_per_sec,
            mem_p50_ns: b.mem_p50_ns,
            fsync_p50_ms: b.fsync_p50_ms,
        });
        let mut opts = BenchOptions::micro_canary();
        opts.max_wall_ms = self.canary_gate.config().max_wall_ms.clamp(1, 50);
        let report = run_bench(&opts, baseline.as_ref(), self.canary_gate.config());

        if stored.is_none() {
            let base = CanaryBaseline::from_report(&report);
            self.store
                .save_baseline(now_s, base.ops_per_sec, base.mem_p50_ns, base.fsync_p50_ms)
                .map_err(|e| format!("save initial canary baseline: {e}"))?;
        }
        let summary = to_summary(&report);
        self.store.record_canary(&summary).map_err(|e| format!("record canary summary: {e}"))?;
        frame.canary = Some(summary);
        self.canary_gate.record_run(now_s);
        Ok(())
    }

    fn evaluate_alerts(&mut self, frame: &mut TelemetryFrame, now_s: i64) -> Result<(), String> {
        let mut monthly_bytes: u64 = 0;
        for iface in &frame.net {
            let (rx, tx) = self.store.query_monthly_bytes(&iface.name, now_s).unwrap_or((0, 0));
            monthly_bytes = monthly_bytes.saturating_add(rx).saturating_add(tx);
        }
        for acc in self.net_accums.values() {
            monthly_bytes = monthly_bytes.saturating_add(acc.rx_bytes).saturating_add(acc.tx_bytes);
        }
        let transitions = evaluate_host_alerts(frame, monthly_bytes, &self.thresholds, &mut self.alert_engine, now_s);
        frame.health.active_alerts = self.alert_engine.active_alerts();
        frame.health.degraded |= !frame.health.active_alerts.is_empty();

        let transition_keys: HashSet<&str> = transitions.iter().map(|t| t.key.as_str()).collect();
        let changed: Vec<&AlertState> = self
            .alert_engine
            .states()
            .iter()
            .filter(|(key, state)| {
                transition_keys.contains(key.as_str())
                    || self.persisted_alert_keys.get(*key) != Some(&AlertPersistKey::from_state(state))
            })
            .map(|(_, state)| state)
            .collect();
        if !changed.is_empty() {
            self.store.save_alerts_batch(&changed).map_err(|e| format!("save alerts batch: {e}"))?;
            for state in changed {
                self.persisted_alert_keys.insert(state.key.clone(), AlertPersistKey::from_state(state));
            }
        }
        Ok(())
    }

    fn sync_all_alerts(&mut self) -> Result<(), String> {
        let all: Vec<&AlertState> = self.alert_engine.states().values().collect();
        if all.is_empty() {
            return Ok(());
        }
        self.store.save_alerts_batch(&all).map_err(|e| format!("sync alerts batch: {e}"))?;
        for state in all {
            self.persisted_alert_keys.insert(state.key.clone(), AlertPersistKey::from_state(state));
        }
        Ok(())
    }

    fn update_control(&self, frame: &TelemetryFrame) {
        let status_val = if let Ok(mut guard) = self.control_state.lock() {
            guard.ticks = self.seq;
            guard.latest_frame = Some(frame.clone());
            guard.alerts = self.alert_engine.states().values().cloned().collect();
            Some(guard.status_json())
        } else {
            None
        };
        if let (Some(handle), Some(val)) = (&self.control_handle, status_val) {
            handle.update_status_snapshot(val);
        }
    }

    fn flush(&mut self, bucket_ts: i64, now_s: i64) -> Result<FlushCounts, String> {
        self.delta_tracker.prune_stale(600.0, now_s as f64);
        if let Some(frame) = &self.latest_frame {
            let active_mount_keys: BTreeSet<String> =
                frame.mounts.iter().map(|m| format!("host.disk.space:{}", m.mountpoint)).collect();
            self.alert_engine.prune_inactive_prefix("host.disk.space:", &active_mount_keys);
            self.persisted_alert_keys.retain(|k, _| self.alert_engine.states().contains_key(k));
        }
        self.sync_all_alerts()?;
        let counts = flush_rollups(
            &mut self.store,
            &mut self.net_accums,
            &mut self.metric_rings,
            bucket_ts,
            self.cfg.textfile.as_deref(),
            self.latest_frame.as_ref(),
        )?;
        if let Ok(mut guard) = self.control_state.lock() {
            guard.flushes = guard.flushes.saturating_add(1);
        }
        Ok(counts)
    }
}
