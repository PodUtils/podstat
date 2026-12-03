// SPDX-License-Identifier: 0BSD
//! Local `pod-control` Unix socket server exposing live snapshots and status.

use crate::paths::now_unix_s;
use podstat_schema::hostinfo::HostInfoV1;
use podstat_schema::prober::AlertState;
use podstat_schema::telemetry::TelemetryFrame;
#[cfg(unix)]
use podstat_schema::{Envelope, SCHEMA_SNAPSHOT_V1};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// Shared daemon state read by the local `pod-control` socket handler.
#[derive(Debug)]
pub struct ControlState {
    pub node_id: String,
    pub started_at_s: i64,
    pub ticks: u64,
    pub flushes: u64,
    pub latest_frame: Option<TelemetryFrame>,
    pub alerts: Vec<AlertState>,
    pub info: Option<HostInfoV1>,
    pub stop_flag: Arc<AtomicBool>,
}

impl ControlState {
    /// Create initial shared control state for a daemon session.
    pub fn new(node_id: String, stop_flag: Arc<AtomicBool>) -> Self {
        Self {
            node_id,
            started_at_s: now_unix_s(),
            ticks: 0,
            flushes: 0,
            latest_frame: None,
            alerts: Vec::new(),
            info: None,
            stop_flag,
        }
    }

    /// Build the concise JSON status object answered by `status` and cached in snapshots.
    pub fn status_json(&self) -> Value {
        let active_alerts = self.alerts.iter().filter(|a| a.active).count();
        let degraded = self.latest_frame.as_ref().is_some_and(|f| f.health.degraded) || active_alerts > 0;
        let last_ts_ms = self.latest_frame.as_ref().map(|f| f.ts_ms);
        json!({
            "node_id": self.node_id,
            "uptime_s": now_unix_s().saturating_sub(self.started_at_s).max(0),
            "ticks": self.ticks,
            "flushes": self.flushes,
            "has_frame": self.latest_frame.is_some(),
            "last_ts_ms": last_ts_ms,
            "active_alerts": active_alerts,
            "degraded": degraded,
        })
    }
}

/// Active handle to the background `pod-control` server.
#[cfg(unix)]
pub struct ControlHandle {
    server: pod_control::unix::Server,
    snapshot: pod_control::Snapshot,
    shutdown: Arc<AtomicBool>,
}

#[cfg(unix)]
impl ControlHandle {
    /// Bind `path` and spawn the control request handler thread.
    pub fn start(path: &Path, state: Arc<Mutex<ControlState>>) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create control socket dir {}: {e}", parent.display()))?;
        }
        let catalogue = pod_control::Catalogue::new(vec![
            pod_control::Extra::new(
                "snapshot",
                pod_control::Tier::Read,
                "Return the latest telemetry snapshot envelope.",
            ),
            pod_control::Extra::new(
                "info",
                pod_control::Tier::Read,
                "Return structured hardware and runtime inventory.",
            ),
            pod_control::Extra::new("alerts", pod_control::Tier::Read, "Return persisted and active host alerts."),
        ])
        .map_err(|e| format!("build control catalogue failed: {e}"))?;

        let settings = pod_control::Settings::new("podstat", env!("CARGO_PKG_VERSION"));
        let (server, incoming) = pod_control::unix::serve(path, settings, catalogue)
            .map_err(|e| format!("bind control socket {}: {e}", path.display()))?;
        let snapshot = server.snapshot();
        if let Ok(guard) = state.lock() {
            snapshot.set(guard.status_json());
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        std::thread::spawn(move || {
            let mut host = PodstatControlHost { state };
            while !shutdown_bg.load(Ordering::Relaxed) {
                incoming.answer_waiting(&mut host, std::time::Duration::from_millis(200));
            }
        });

        Ok(Self { server, snapshot, shutdown })
    }

    /// Refresh the cached `status` snapshot served when the daemon is busy.
    pub fn update_status_snapshot(&self, status: Value) {
        self.snapshot.set(status);
    }

    /// Return the bound socket path.
    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        self.server.path()
    }
}

#[cfg(unix)]
impl Drop for ControlHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

#[cfg(not(unix))]
pub struct ControlHandle;

#[cfg(not(unix))]
impl ControlHandle {
    pub fn start(path: &Path, _state: Arc<Mutex<ControlState>>) -> Result<Self, String> {
        Err(format!("control socket {} requires a Unix host", path.display()))
    }

    pub fn update_status_snapshot(&self, _status: Value) {}
}

#[cfg(unix)]
struct PodstatControlHost {
    state: Arc<Mutex<ControlState>>,
}

#[cfg(unix)]
impl pod_control::Host for PodstatControlHost {
    fn status(&mut self, _cx: &mut pod_control::Context) -> pod_control::Outcome {
        let guard = self.state.lock().map_err(|_| lock_fault())?;
        Ok(guard.status_json())
    }

    fn metrics(&mut self, _cx: &mut pod_control::Context) -> Result<pod_control::Metrics, pod_control::Fault> {
        let guard = self.state.lock().map_err(|_| lock_fault())?;
        let mut metrics = pod_control::Metrics::default();
        metrics.counters.insert("ticks".to_string(), guard.ticks);
        metrics.counters.insert("flushes".to_string(), guard.flushes);
        let kmsg_total: u64 = guard.latest_frame.as_ref().map_or(0, |f| f.health.counts.values().copied().sum());
        metrics.counters.insert("kmsg_events".to_string(), kmsg_total);

        let active = guard.alerts.iter().filter(|a| a.active).count() as i64;
        metrics.gauges.insert("active_alerts".to_string(), active);
        let degraded = i64::from(guard.latest_frame.as_ref().is_some_and(|f| f.health.degraded) || active > 0);
        metrics.gauges.insert("degraded".to_string(), degraded);
        if let Some(cpu) = guard.latest_frame.as_ref().and_then(|f| f.cpu.as_ref()) {
            metrics.gauges.insert("cpu_steal_milli_pct".to_string(), (cpu.steal_pct * 1000.0).round() as i64);
        }
        if let Some(mem) = guard.latest_frame.as_ref().and_then(|f| f.mem.as_ref()) {
            metrics.gauges.insert("mem_used_bytes".to_string(), i64::try_from(mem.used_bytes).unwrap_or(i64::MAX));
        }
        Ok(metrics)
    }

    fn reload(&mut self, _cx: &mut pod_control::Context) -> pod_control::Outcome {
        Ok(json!({ "reloaded": false, "note": "reload requires restart" }))
    }

    fn drain(&mut self, drain: pod_control::Drain, _cx: &mut pod_control::Context) -> pod_control::Outcome {
        let guard = self.state.lock().map_err(|_| lock_fault())?;
        if drain.exit {
            guard.stop_flag.store(true, Ordering::SeqCst);
        }
        Ok(json!({ "draining": true, "exit": drain.exit }))
    }

    fn stop(&mut self, _cx: &mut pod_control::Context) -> pod_control::Outcome {
        let guard = self.state.lock().map_err(|_| lock_fault())?;
        guard.stop_flag.store(true, Ordering::SeqCst);
        Ok(json!({ "stopping": true }))
    }

    fn extra(&mut self, name: &str, _params: &Value, _cx: &mut pod_control::Context) -> pod_control::Outcome {
        match name {
            "snapshot" => {
                let frame = {
                    let guard = self.state.lock().map_err(|_| lock_fault())?;
                    guard.latest_frame.clone()
                };
                let Some(frame) = frame else {
                    return Err(pod_control::Fault::new(
                        pod_control::Code::Busy,
                        "no telemetry snapshot collected yet",
                    ));
                };
                let env = Envelope::new(SCHEMA_SNAPSHOT_V1, frame.node_id.clone(), frame.seq, frame.ts_ms, frame);
                serde_json::to_value(env).map_err(|e| {
                    pod_control::Fault::new(pod_control::Code::Internal, format!("serialize snapshot: {e}"))
                })
            }
            "info" => {
                // Release lock before probing host inventory so daemon ticks do not block.
                let cached = {
                    let guard = self.state.lock().map_err(|_| lock_fault())?;
                    guard.info.clone()
                };
                let info = match cached {
                    Some(info) => info,
                    None => {
                        let collected = podstat_sysinfo::hostinfo::collect_host_info();
                        if let Ok(mut guard) = self.state.lock() {
                            guard.info = Some(collected.clone());
                        }
                        collected
                    }
                };
                serde_json::to_value(info).map_err(|e| {
                    pod_control::Fault::new(pod_control::Code::Internal, format!("serialize host info: {e}"))
                })
            }
            "alerts" => {
                let alerts = {
                    let guard = self.state.lock().map_err(|_| lock_fault())?;
                    guard.alerts.clone()
                };
                serde_json::to_value(alerts)
                    .map_err(|e| pod_control::Fault::new(pod_control::Code::Internal, format!("serialize alerts: {e}")))
            }
            _ => Err(pod_control::Fault::new(pod_control::Code::Unsupported, "unknown control method")),
        }
    }
}

#[cfg(unix)]
fn lock_fault() -> pod_control::Fault {
    pod_control::Fault::new(pod_control::Code::Internal, "control state lock poisoned")
}
