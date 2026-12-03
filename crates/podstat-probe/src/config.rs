// SPDX-License-Identifier: 0BSD
//! Configuration types and atomic state persistence for `podstat-probe`.

use podstat_core::dual_clock::NodeClockState;
use podstat_schema::prober::{AlertState, HeartbeatV1, TargetProbeResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_OPEN_AFTER_FAILURES: u32 = 3;
const DEFAULT_CLOSE_AFTER_OK: u32 = 1;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_EXPECTED_STATUS: u16 = 200;
const DEFAULT_HEARTBEAT_INTERVAL_S: u64 = 60;
const DEFAULT_HEARTBEAT_INTERVAL_MULT: u64 = 2;
const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
const DEFAULT_SMTP_PORT: u16 = 587;
const MAX_TEMP_ATTEMPTS: usize = 32;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_open_after_failures() -> u32 {
    DEFAULT_OPEN_AFTER_FAILURES
}

fn default_close_after_ok() -> u32 {
    DEFAULT_CLOSE_AFTER_OK
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_expected_status() -> u16 {
    DEFAULT_EXPECTED_STATUS
}

fn default_heartbeat_interval_s() -> u64 {
    DEFAULT_HEARTBEAT_INTERVAL_S
}

fn default_heartbeat_interval_mult() -> u64 {
    DEFAULT_HEARTBEAT_INTERVAL_MULT
}

fn default_github_api_base() -> String {
    DEFAULT_GITHUB_API_BASE.to_string()
}

fn default_smtp_port() -> u16 {
    DEFAULT_SMTP_PORT
}

fn default_true() -> bool {
    true
}

/// Top-level prober configuration loaded from TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeConfig {
    pub vantage: String,
    #[serde(default = "default_open_after_failures")]
    pub open_after_failures: u32,
    #[serde(default = "default_close_after_ok")]
    pub close_after_ok: u32,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub https_targets: Vec<HttpsTargetConfig>,
    #[serde(default)]
    pub podssh_targets: Vec<PodsshTargetConfig>,
    #[serde(default)]
    pub heartbeats: Vec<HeartbeatTargetConfig>,
    #[serde(default)]
    pub peer_vantages: Vec<PeerVantageConfig>,
    #[serde(default)]
    pub sinks: AlertSinksConfig,
}

impl ProbeConfig {
    /// Parses a `ProbeConfig` from TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, String> {
        let cfg: Self = toml::from_str(text).map_err(|e| format!("parse probe config failed: {e}"))?;
        if cfg.vantage.trim().is_empty() {
            return Err("probe config requires a non-empty vantage name".to_string());
        }
        Ok(cfg)
    }

    /// Reads and parses a `ProbeConfig` from a TOML file.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read probe config {}: {e}", path.display()))?;
        Self::from_toml_str(&text)
    }
}

/// Configuration for one HTTP or HTTPS reachability probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpsTargetConfig {
    pub name: String,
    pub url: String,
    #[serde(default = "default_expected_status")]
    pub expected_status: u16,
    #[serde(default)]
    pub expect_substring: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
}

/// Configuration for one `podssh` reachability probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodsshTargetConfig {
    pub name: String,
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub binary: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl PodsshTargetConfig {
    /// Returns the configured binary path or the default `"podssh"`.
    pub fn effective_binary(&self) -> &str {
        self.binary.as_deref().unwrap_or("podssh")
    }
}

/// Configuration for dual-clock heartbeat evaluation of one node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatTargetConfig {
    pub node: String,
    #[serde(default)]
    pub source_file: Option<PathBuf>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default = "default_heartbeat_interval_s")]
    pub interval_s: u64,
    #[serde(default = "default_heartbeat_interval_mult")]
    pub interval_mult: u64,
    #[serde(default)]
    pub stall_thresholds: BTreeMap<String, u64>,
    #[serde(default)]
    pub canary_url: Option<String>,
    #[serde(default)]
    pub canary_expect: Option<String>,
}

/// Peer vantage state source used for multi-vantage disagreement detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerVantageConfig {
    pub name: String,
    #[serde(default)]
    pub state_file: Option<PathBuf>,
    #[serde(default)]
    pub url: Option<String>,
}

/// Collection of outbound alert sinks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertSinksConfig {
    #[serde(default)]
    pub webhooks: Vec<WebhookSinkConfig>,
    #[serde(default)]
    pub github_issues: Vec<GitHubIssueSinkConfig>,
    #[serde(default)]
    pub smtp: Vec<SmtpSinkConfig>,
}

/// Webhook sink posting JSON `AlertTransition` payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookSinkConfig {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// GitHub Issues sink opening one issue on failure and closing it on recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubIssueSinkConfig {
    #[serde(default = "default_github_api_base")]
    pub api_base: String,
    pub repo: String,
    pub token_env: String,
    #[serde(default)]
    pub labels: Vec<String>,
}

/// SMTP email sink delivering alert transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpSinkConfig {
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub use_starttls: bool,
    pub from: String,
    pub to: Vec<String>,
    #[serde(default)]
    pub username_env: Option<String>,
    #[serde(default)]
    pub password_env: Option<String>,
}

/// Persisted dual-clock state for one monitored node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedNodeClock {
    pub node: String,
    pub last_heartbeat_seen_s: Option<i64>,
    pub rtt_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<HeartbeatV1>,
    pub first_expected_s: i64,
}

impl PersistedNodeClock {
    /// Converts a `NodeClockState` into its persisted form.
    pub fn from_clock_state(state: &NodeClockState) -> Self {
        Self {
            node: state.node.clone(),
            last_heartbeat_seen_s: state.last_heartbeat_seen_s,
            rtt_ms: state.rtt_ms,
            last_heartbeat: state.last_heartbeat.clone(),
            first_expected_s: state.first_expected_s,
        }
    }

    /// Converts this persisted record back into a `NodeClockState`.
    pub fn to_clock_state(&self) -> NodeClockState {
        NodeClockState {
            node: self.node.clone(),
            last_heartbeat_seen_s: self.last_heartbeat_seen_s,
            rtt_ms: self.rtt_ms,
            last_heartbeat: self.last_heartbeat.clone(),
            first_expected_s: self.first_expected_s,
        }
    }
}

/// Persisted prober state written atomically after each probe cycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeStateFile {
    pub vantage: String,
    pub last_run_s: i64,
    #[serde(default)]
    pub alerts: BTreeMap<String, AlertState>,
    #[serde(default)]
    pub last_probes: Vec<TargetProbeResult>,
    #[serde(default)]
    pub node_clocks: BTreeMap<String, PersistedNodeClock>,
}

impl ProbeStateFile {
    /// Creates an empty state record for `vantage`.
    pub fn new(vantage: impl Into<String>) -> Self {
        Self {
            vantage: vantage.into(),
            last_run_s: 0,
            alerts: BTreeMap::new(),
            last_probes: Vec::new(),
            node_clocks: BTreeMap::new(),
        }
    }

    /// Loads an existing state file from disk.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read probe state {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("parse probe state {}: {e}", path.display()))
    }

    /// Loads `path` when present, or returns a clean state when the file does not exist.
    pub fn load_or_new(path: &Path, vantage: &str) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("parse probe state {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::new(vantage)),
            Err(e) => Err(format!("read probe state {}: {e}", path.display())),
        }
    }

    /// Serializes and writes the state file atomically via a temporary file and rename.
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("create state dir {}: {e}", parent.display()))?;
        }

        let payload = serde_json::to_vec_pretty(self).map_err(|e| format!("serialize probe state failed: {e}"))?;

        let (tmp_path, mut file) =
            create_unique_temp_file(path).map_err(|e| format!("create temp state for {}: {e}", path.display()))?;
        let write_result = (|| -> std::io::Result<()> {
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);

        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("write temp state {}: {e}", tmp_path.display()));
        }

        if let Err(e) = replace_file(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("rename state {} -> {}: {e}", tmp_path.display(), path.display()));
        }

        Ok(())
    }
}

fn create_unique_temp_file(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut last_err = None;
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let tmp_path = temp_path_for(path);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create unique temp state file")
    }))
}

fn temp_path_for(path: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("probe-state.json");
    let tmp_name = format!(".{name}.tmp.{pid}.{nanos}.{seq}");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) if to.exists() => {
            std::fs::remove_file(to)?;
            std::fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}
