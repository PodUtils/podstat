// SPDX-License-Identifier: 0BSD
//! End-to-end probe cycle runner: HTTP/HTTPS, `podssh`, dual-clock heartbeats,
//! multi-vantage disagreement detection, alert hysteresis, and sink delivery.

use crate::config::{HeartbeatTargetConfig, PeerVantageConfig, PersistedNodeClock, ProbeConfig, ProbeStateFile};
use crate::http_probe::{HttpClient, probe_https_target};
use crate::sinks::deliver_transition_detailed;
use crate::ssh_probe::probe_podssh_target;
use podstat_core::alerts::{AlertEngine, AlertPolicy, detect_vantage_disagreements};
use podstat_core::dual_clock::{DualClockConfig, NodeClockState, evaluate};
use podstat_schema::SCHEMA_PROBE_V1;
use podstat_schema::prober::{
    AlertSeverity, AlertTransition, DualClockVerdict, HeartbeatV1, NodeEvalReport, ProbeReportV1, TargetProbeResult,
};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

const MAX_CONCURRENT_PROBES: usize = 16;
const STALE_LOCK_AGE: Duration = Duration::from_secs(5 * 60);

/// Sibling lockfile guard preventing concurrent probe cycles on the same state file.
pub(crate) struct StateFileLock {
    path: PathBuf,
}

impl StateFileLock {
    /// Acquires `<state_path>.lock`, removing a lock older than five minutes.
    pub(crate) fn acquire(state_path: &Path) -> Result<Self, String> {
        Self::acquire_with_max_age(state_path, STALE_LOCK_AGE)
    }

    pub(crate) fn acquire_with_max_age(state_path: &Path, max_age: Duration) -> Result<Self, String> {
        let lock_path = lock_path_for(state_path);
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("create state lock dir {}: {e}", parent.display()))?;
        }

        for attempt in 0..2 {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&lock_path) {
                Ok(mut file) => {
                    let _ = writeln!(file, "pid={}", std::process::id());
                    return Ok(Self { path: lock_path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt == 0 && is_stale_lock(&lock_path, max_age) {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    return Err(format!("probe state lock {} is already held by another run", lock_path.display()));
                }
                Err(e) => {
                    return Err(format!("create state lock {}: {e}", lock_path.display()));
                }
            }
        }

        Err(format!("probe state lock {} is already held by another run", lock_path.display()))
    }
}

impl Drop for StateFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(crate) fn lock_path_for(state_path: &Path) -> PathBuf {
    let mut os = state_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn is_stale_lock(lock_path: &Path, max_age: Duration) -> bool {
    let Ok(meta) = std::fs::metadata(lock_path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now().duration_since(modified).is_ok_and(|age| age > max_age)
}

/// Runs one full probe cycle using environment proxy and environment secrets.
pub async fn run_probe_cycle(cfg: &ProbeConfig, state_path: &Path, now_s: i64) -> Result<ProbeReportV1, String> {
    let http = HttpClient::new();
    run_probe_cycle_with_env(cfg, state_path, now_s, &http, &|k| std::env::var(k).ok()).await
}

/// Runs one full probe cycle with caller-provided HTTP client and environment lookup.
pub async fn run_probe_cycle_with_env<F>(
    cfg: &ProbeConfig,
    state_path: &Path,
    now_s: i64,
    http: &HttpClient,
    env_get: &F,
) -> Result<ProbeReportV1, String>
where
    F: Fn(&str) -> Option<String>,
{
    let _state_lock = StateFileLock::acquire(state_path)?;
    let mut state = ProbeStateFile::load_or_new(state_path, &cfg.vantage)?;
    let default_timeout = Duration::from_millis(cfg.timeout_ms.max(1));

    let probes = run_target_probes_concurrently(cfg, http, now_s).await?;

    let mut heartbeats = Vec::with_capacity(cfg.heartbeats.len());
    for hb_cfg in &cfg.heartbeats {
        let mut clock = state
            .node_clocks
            .get(&hb_cfg.node)
            .map(PersistedNodeClock::to_clock_state)
            .unwrap_or_else(|| NodeClockState::new(&hb_cfg.node, now_s));

        if let Some((hb, rtt_ms)) = fetch_heartbeat(hb_cfg, http, default_timeout).await
            && hb.node == hb_cfg.node
            && is_newer_heartbeat(clock.last_heartbeat.as_ref(), &hb)
        {
            let seen_at_s = if hb.sent_at_s > 0 && hb.sent_at_s <= now_s { hb.sent_at_s } else { now_s };
            clock.record_heartbeat(hb, seen_at_s, rtt_ms);
        }

        let canary_ok = check_canary(hb_cfg, http, default_timeout).await;
        let dc_cfg = DualClockConfig {
            heartbeat_interval_s: hb_cfg.interval_s,
            interval_mult: hb_cfg.interval_mult,
            min_dead_after_s: 1,
            rtt_mult: 4,
            stall_thresholds: hb_cfg.stall_thresholds.clone(),
        };
        let eval = evaluate(&clock, now_s, &dc_cfg, canary_ok);
        state.node_clocks.insert(hb_cfg.node.clone(), PersistedNodeClock::from_clock_state(&clock));
        heartbeats.push(eval);
    }

    let mut all_vantage_results = probes.clone();
    for peer in &cfg.peer_vantages {
        let peer_results = load_peer_probes(peer, http, default_timeout).await;
        all_vantage_results.extend(peer_results);
    }
    let disagreements = detect_vantage_disagreements(&all_vantage_results);

    let mut engine = AlertEngine::from_states(std::mem::take(&mut state.alerts));
    let probe_policy =
        AlertPolicy { open_after_failures: cfg.open_after_failures.max(1), close_after_ok: cfg.close_after_ok.max(1) };
    let heartbeat_policy = AlertPolicy { open_after_failures: 1, close_after_ok: cfg.close_after_ok.max(1) };

    let mut transitions: Vec<AlertTransition> = Vec::new();
    for probe in &probes {
        let key = format!("probe:{}:{}", probe.kind, probe.target);
        let msg = if probe.ok {
            "target reachable".to_string()
        } else {
            probe.error.clone().unwrap_or_else(|| "probe failed".to_string())
        };
        if let Some(tr) = engine.record(&key, probe.ok, AlertSeverity::Critical, &msg, now_s, &probe_policy) {
            transitions.push(tr);
        }
    }

    for eval in &heartbeats {
        record_heartbeat_alerts(&mut engine, eval, now_s, &heartbeat_policy, &mut transitions);
    }

    let mut sink_errors: Vec<String> = Vec::new();
    for tr in &mut transitions {
        let outcome = deliver_transition_detailed(tr, &cfg.sinks, http, env_get).await;
        sink_errors.extend(outcome.errors);
        if tr.opened {
            if let Some(ext_ref) = outcome.external_ref {
                engine.set_external_ref(&tr.key, Some(ext_ref.clone()));
                tr.external_ref = Some(ext_ref);
            }
        } else if outcome.github_close_ok {
            engine.set_external_ref(&tr.key, None);
        }
    }

    state.vantage = cfg.vantage.clone();
    state.last_run_s = now_s;
    state.alerts = engine.into_states();
    state.last_probes = probes.clone();
    state.save_atomic(state_path)?;

    let ok = probes.iter().all(|p| p.ok)
        && heartbeats.iter().all(|h| h.verdict == DualClockVerdict::Ok && h.canary_ok != Some(false))
        && disagreements.is_empty();

    Ok(ProbeReportV1 {
        schema: SCHEMA_PROBE_V1.to_string(),
        vantage: cfg.vantage.clone(),
        ts_s: now_s,
        probes,
        heartbeats,
        disagreements,
        transitions,
        sink_errors,
        ok,
    })
}

async fn run_target_probes_concurrently(
    cfg: &ProbeConfig,
    http: &HttpClient,
    now_s: i64,
) -> Result<Vec<TargetProbeResult>, String> {
    let total = cfg.https_targets.len() + cfg.podssh_targets.len();
    if total == 0 {
        return Ok(Vec::new());
    }

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES));
    let mut join_set: JoinSet<(usize, TargetProbeResult)> = JoinSet::new();
    let timeout_ms = cfg.timeout_ms;

    for (idx, target) in cfg.https_targets.iter().enumerate() {
        let sem = sem.clone();
        let http = http.clone();
        let target = target.clone();
        let vantage = cfg.vantage.clone();
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let res = probe_https_target(&http, &target, &vantage, timeout_ms, now_s).await;
            (idx, res)
        });
    }

    let ssh_offset = cfg.https_targets.len();
    for (idx, target) in cfg.podssh_targets.iter().enumerate() {
        let sem = sem.clone();
        let target = target.clone();
        let vantage = cfg.vantage.clone();
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let res = probe_podssh_target(&target, &vantage, timeout_ms, now_s).await;
            (ssh_offset + idx, res)
        });
    }

    let mut indexed: Vec<(usize, TargetProbeResult)> = Vec::with_capacity(total);
    while let Some(joined) = join_set.join_next().await {
        let pair = joined.map_err(|e| format!("probe task failed: {e}"))?;
        indexed.push(pair);
    }

    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, res)| res).collect())
}

fn record_heartbeat_alerts(
    engine: &mut AlertEngine,
    eval: &NodeEvalReport,
    now_s: i64,
    policy: &AlertPolicy,
    transitions: &mut Vec<AlertTransition>,
) {
    let key = format!("heartbeat:{}", eval.node);
    let (ok, severity, msg) = match &eval.verdict {
        DualClockVerdict::Ok => (true, AlertSeverity::Warn, "heartbeat ok".to_string()),
        DualClockVerdict::Stalled { key: stalled_key, age_s, threshold_s } => {
            (false, AlertSeverity::Warn, format!("progress stalled on {stalled_key}: {age_s}s > {threshold_s}s"))
        }
        DualClockVerdict::Silent { silent_s, dead_after_s } => {
            (false, AlertSeverity::Critical, format!("node silent for {silent_s}s (threshold {dead_after_s}s)"))
        }
    };
    if let Some(tr) = engine.record(&key, ok, severity, &msg, now_s, policy) {
        transitions.push(tr);
    }

    if let Some(canary_ok) = eval.canary_ok {
        let canary_key = format!("canary:{}", eval.node);
        let canary_msg = if canary_ok {
            "outside canary verified".to_string()
        } else {
            "outside canary verification failed".to_string()
        };
        if let Some(tr) = engine.record(&canary_key, canary_ok, AlertSeverity::Critical, &canary_msg, now_s, policy) {
            transitions.push(tr);
        }
    }
}

fn is_newer_heartbeat(prev: Option<&HeartbeatV1>, next: &HeartbeatV1) -> bool {
    match prev {
        None => true,
        Some(old) => (next.sent_at_s, next.seq) > (old.sent_at_s, old.seq),
    }
}

async fn fetch_heartbeat(
    cfg: &HeartbeatTargetConfig,
    http: &HttpClient,
    timeout: Duration,
) -> Option<(HeartbeatV1, u64)> {
    if let Some(path) = &cfg.source_file {
        let text = std::fs::read_to_string(path).ok()?;
        let hb: HeartbeatV1 = serde_json::from_str(&text).ok()?;
        return Some((hb, 0));
    }
    if let Some(url) = &cfg.source_url {
        let started = Instant::now();
        let (status, body) = http.get_text(url, timeout, None).await.ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let rtt_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let hb: HeartbeatV1 = serde_json::from_str(&body).ok()?;
        return Some((hb, rtt_ms));
    }
    None
}

async fn check_canary(cfg: &HeartbeatTargetConfig, http: &HttpClient, timeout: Duration) -> Option<bool> {
    let url = cfg.canary_url.as_deref()?;
    let Ok((status, body)) = http.get_text(url, timeout, None).await else {
        return Some(false);
    };
    if !(200..300).contains(&status) {
        return Some(false);
    }
    let matched = cfg.canary_expect.as_deref().is_none_or(|needle| body.contains(needle));
    Some(matched)
}

async fn load_peer_probes(peer: &PeerVantageConfig, http: &HttpClient, timeout: Duration) -> Vec<TargetProbeResult> {
    let raw = if let Some(path) = &peer.state_file {
        std::fs::read_to_string(path).ok()
    } else if let Some(url) = &peer.url {
        match http.get_text(url, timeout, None).await {
            Ok((status, body)) if (200..300).contains(&status) => Some(body),
            _ => None,
        }
    } else {
        None
    };

    let Some(text) = raw else {
        return Vec::new();
    };
    let mut results = parse_peer_payload(&text);
    for res in &mut results {
        if res.vantage.trim().is_empty() {
            res.vantage = peer.name.clone();
        }
    }
    results
}

fn parse_peer_payload(text: &str) -> Vec<TargetProbeResult> {
    if let Ok(state) = serde_json::from_str::<ProbeStateFile>(text) {
        return state.last_probes;
    }
    if let Ok(report) = serde_json::from_str::<ProbeReportV1>(text) {
        return report.probes;
    }
    serde_json::from_str::<Vec<TargetProbeResult>>(text).unwrap_or_default()
}
