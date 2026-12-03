// SPDX-License-Identifier: 0BSD
//! Zero-config database path resolution, daemon configuration, and time helpers.

use crate::cli::DaemonArgs;
use podstat_bench::IdleCanaryConfig;
use podstat_core::HostThresholdConfig;
use podstat_store::{RollupPeriod, civil_from_days};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SYSTEM_DB_DIR: &str = "/var/lib/podstat";
const DB_FILE_NAME: &str = "podstat.db";
const DEFAULT_INTERVAL_S: u64 = 10;
const DEFAULT_FLUSH_INTERVAL_S: u64 = 300;
const DEFAULT_CHECKPOINT_INTERVAL_S: u64 = 1_800;

fn default_interval_s() -> u64 {
    DEFAULT_INTERVAL_S
}

fn default_flush_interval_s() -> u64 {
    DEFAULT_FLUSH_INTERVAL_S
}

fn default_checkpoint_interval_s() -> u64 {
    DEFAULT_CHECKPOINT_INTERVAL_S
}

/// Configuration for `podstat daemon` loaded from optional TOML or defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub node_id: Option<String>,
    #[serde(default = "default_interval_s")]
    pub interval_s: u64,
    #[serde(default = "default_flush_interval_s")]
    pub flush_interval_s: u64,
    #[serde(default = "default_checkpoint_interval_s")]
    pub checkpoint_interval_s: u64,
    pub include_ifaces: Vec<String>,
    pub exclude_ifaces: Vec<String>,
    pub monthly_quota_gib: Option<f64>,
    pub thresholds: HostThresholdConfig,
    pub canary: IdleCanaryConfig,
    pub heartbeat_out: Option<PathBuf>,
    pub textfile: Option<PathBuf>,
    pub control_socket: Option<PathBuf>,
    pub progress_file: Option<PathBuf>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            node_id: None,
            interval_s: DEFAULT_INTERVAL_S,
            flush_interval_s: DEFAULT_FLUSH_INTERVAL_S,
            checkpoint_interval_s: DEFAULT_CHECKPOINT_INTERVAL_S,
            include_ifaces: Vec::new(),
            exclude_ifaces: Vec::new(),
            monthly_quota_gib: None,
            thresholds: HostThresholdConfig::default(),
            canary: IdleCanaryConfig::default(),
            heartbeat_out: None,
            textfile: None,
            control_socket: None,
            progress_file: None,
        }
    }
}

impl DaemonConfig {
    /// Parse a daemon configuration from TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| format!("parse daemon config failed: {e}"))
    }

    /// Load optional TOML config and apply command-line overrides.
    pub fn load_with_args(args: &DaemonArgs) -> Result<Self, String> {
        let mut cfg = if let Some(path) = &args.config {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("read daemon config {}: {e}", path.display()))?;
            Self::from_toml_str(&text)?
        } else {
            Self::default()
        };

        if let Some(interval) = args.interval {
            cfg.interval_s = interval;
        }
        cfg.interval_s = cfg.interval_s.max(1);
        cfg.flush_interval_s = cfg.flush_interval_s.max(cfg.interval_s);
        cfg.checkpoint_interval_s = cfg.checkpoint_interval_s.max(cfg.flush_interval_s);

        if let Some(path) = &args.textfile {
            cfg.textfile = Some(path.clone());
        }
        if let Some(path) = &args.control_socket {
            cfg.control_socket = Some(path.clone());
        }
        if let Some(path) = &args.heartbeat_out {
            cfg.heartbeat_out = Some(path.clone());
        }
        if args.canary {
            cfg.canary.enabled = true;
        }

        Ok(cfg)
    }

    /// Return the configured node identifier or detect the local hostname.
    pub fn effective_node_id(&self) -> String {
        if let Some(id) = &self.node_id {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        detect_hostname()
    }

    /// Return threshold settings with `monthly_quota_gib` applied when set.
    pub fn effective_thresholds(&self) -> HostThresholdConfig {
        let mut thresholds = self.thresholds.clone();
        if thresholds.monthly_quota_bytes.is_none()
            && let Some(gib) = self.monthly_quota_gib
            && gib.is_finite()
            && gib > 0.0
        {
            let bytes = (gib * 1_073_741_824.0).round();
            thresholds.monthly_quota_bytes = Some(bytes.clamp(1.0, u64::MAX as f64) as u64);
        }
        thresholds
    }
}

/// Detect the local host name without spawning a subprocess.
pub fn detect_hostname() -> String {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    let info = podstat_sysinfo::hostinfo::collect_host_info();
    if !info.hostname.is_empty() && info.hostname != "unknown" {
        return info.hostname;
    }
    for var in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "unknown".to_string()
}

/// Resolve the SQLite database path for read-only commands without mutating the filesystem.
pub fn resolve_db_path_for_read(explicit: Option<&Path>) -> PathBuf {
    let sys_db = Path::new(SYSTEM_DB_DIR).join(DB_FILE_NAME);
    let system_readable = cfg!(unix) && file_readable(&sys_db);
    resolve_db_path_for_read_with(explicit, system_readable, |key| std::env::var_os(key).map(PathBuf::from))
}

/// Pure testable helper for read-only database path resolution.
pub fn resolve_db_path_for_read_with<F>(explicit: Option<&Path>, system_db_readable: bool, env_path: F) -> PathBuf
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if system_db_readable {
        return PathBuf::from(SYSTEM_DB_DIR).join(DB_FILE_NAME);
    }
    user_state_db_path(env_path)
}

/// Resolve the SQLite database path for write commands with privilege-aware zero-config defaults.
pub fn resolve_db_path(explicit: Option<&Path>) -> PathBuf {
    #[cfg(unix)]
    let is_root = pod_core::files::euid() == 0;
    #[cfg(not(unix))]
    let is_root = false;

    let var_lib_writable = dir_writable_non_mutating(Path::new(SYSTEM_DB_DIR));
    resolve_db_path_with(explicit, is_root, var_lib_writable, |key| std::env::var_os(key).map(PathBuf::from))
}

/// Pure testable helper for privilege-aware database path resolution.
pub fn resolve_db_path_with<F>(explicit: Option<&Path>, is_root: bool, var_lib_writable: bool, env_path: F) -> PathBuf
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if is_root || var_lib_writable {
        return PathBuf::from(SYSTEM_DB_DIR).join(DB_FILE_NAME);
    }
    user_state_db_path(env_path)
}

fn user_state_db_path<F>(mut env_path: F) -> PathBuf
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    if let Some(xdg) = env_path("XDG_STATE_HOME").filter(|p| !p.as_os_str().is_empty()) {
        return xdg.join("podstat").join(DB_FILE_NAME);
    }
    if let Some(home) = env_path("HOME").filter(|p| !p.as_os_str().is_empty()) {
        return home.join(".local/state/podstat").join(DB_FILE_NAME);
    }
    std::env::temp_dir().join("podstat").join(DB_FILE_NAME)
}

fn file_readable(path: &Path) -> bool {
    path.is_file() && std::fs::File::open(path).is_ok()
}

#[cfg(unix)]
fn dir_writable_non_mutating(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    let euid = pod_core::files::euid();
    if euid == 0 {
        return true;
    }
    let mode = meta.mode();
    if meta.uid() == euid {
        return (mode & 0o300) == 0o300;
    }
    if (mode & 0o030) == 0o030 && current_gids().contains(&meta.gid()) {
        return true;
    }
    (mode & 0o003) == 0o003
}

#[cfg(unix)]
fn current_gids() -> Vec<u32> {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return Vec::new();
    };
    let mut gids = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Gid:")
            && let Some(egid) = rest.split_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok())
        {
            gids.push(egid);
        } else if let Some(rest) = line.strip_prefix("Groups:") {
            for tok in rest.split_whitespace() {
                if let Ok(g) = tok.parse::<u32>() {
                    gids.push(g);
                }
            }
        }
    }
    gids
}

#[cfg(not(unix))]
fn dir_writable_non_mutating(_dir: &Path) -> bool {
    false
}

/// Write `body` atomically to `path`, creating missing parent directories first.
pub fn atomic_write(path: &Path, body: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    pod_core::files::replace(path, body, pod_core::files::Mode::Exact(0o644))
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

/// Return current wall-clock Unix timestamp in milliseconds.
pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Return current wall-clock Unix timestamp in seconds.
pub fn now_unix_s() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Format a Unix epoch second timestamp in UTC according to rollup period.
pub fn format_utc_ts(ts_s: i64, period: Option<RollupPeriod>) -> String {
    let days = ts_s.div_euclid(86_400);
    let rem = ts_s.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    match period {
        Some(RollupPeriod::FiveMin | RollupPeriod::Hour) => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}Z")
        }
        Some(RollupPeriod::Day | RollupPeriod::Top) => format!("{year:04}-{month:02}-{day:02}"),
        Some(RollupPeriod::Month) => format!("{year:04}-{month:02}"),
        Some(RollupPeriod::Year) => format!("{year:04}"),
        None => format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
    }
}
