// SPDX-License-Identifier: 0BSD
//! Command-line parser for `podstat` (single-source model read by `pod-manual`).

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "podstat",
    version,
    about = "Host telemetry daemon, vnstat and sysstat replacement, and outside prober",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,

    /// Path to the SQLite telemetry database.
    #[arg(long, value_name = "FILE", global = true, env = "PODSTAT_DB")]
    pub db: Option<PathBuf>,

    /// Show 5-minute rollups (vnstat -5).
    #[arg(short = '5', long = "five-min")]
    pub five_min: bool,

    /// Show hourly rollups (vnstat -h).
    #[arg(short = 'H', long = "hourly")]
    pub hourly: bool,

    /// Show daily rollups (vnstat -d).
    #[arg(short = 'd', long = "daily")]
    pub daily: bool,

    /// Show monthly rollups (vnstat -m).
    #[arg(short = 'm', long = "monthly")]
    pub monthly: bool,

    /// Show yearly rollups (vnstat -y).
    #[arg(short = 'y', long = "yearly")]
    pub yearly: bool,

    /// Show top traffic days (vnstat -t).
    #[arg(short = 't', long = "top")]
    pub top: bool,

    /// Stream live traffic and CPU rates (vnstat -l).
    #[arg(short = 'l', long = "live")]
    pub live: bool,

    /// Show network summary or one named interface.
    #[arg(long, value_name = "IFACE", num_args = 0..=1, default_missing_value = "")]
    pub net: Option<String>,

    /// Show CPU, steal, scheduling delay, PSI, and canary trend.
    #[arg(long)]
    pub cpu: bool,

    /// Show disk IOPS, await, queue depth, fsync canary, and mountpoint usage.
    #[arg(long)]
    pub io: bool,

    /// Show memory, swap, vmstat rates, and zswap metrics.
    #[arg(long)]
    pub mem: bool,

    /// Show kernel lockups, hrtimer spikes, OOM events, and active alerts.
    #[arg(long)]
    pub health: bool,

    /// Maximum rows to display in rollup tables.
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the background telemetry collector, rollup writer, and heartbeat emitter.
    Daemon(DaemonArgs),
    /// Run outside HTTPS and node reachability probes and evaluate heartbeats.
    Run(RunArgs),
    /// Run on-demand CPU, memory latency, and storage fsync benchmarks.
    Bench(BenchArgs),
    /// Collect and display structured hardware, storage, network, and runtime inventory.
    Info,
    /// Export current telemetry in Prometheus OpenMetrics text or snapshot JSON format.
    Export(ExportArgs),
    /// Import historical network traffic from a vnstat v2 SQLite database.
    ImportVnstat(ImportVnstatArgs),
    /// Show active and recent alert states.
    Alerts,
    /// Install, inspect, or remove a background service definition via pod-unit.
    Service(ServiceArgs),
    /// Read the manual page for podstat.
    Man(ManArgs),
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Optional TOML configuration file.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Sampling interval in seconds.
    #[arg(long, value_name = "SECS", default_value_t = 10)]
    pub interval: u64,

    /// Run one collection cycle and exit (for testing and cron).
    #[arg(long)]
    pub once: bool,

    /// Optional path to write OpenMetrics textfile output each flush.
    #[arg(long, value_name = "FILE")]
    pub textfile: Option<PathBuf>,

    /// Optional Unix socket path for local control and hub snapshot queries.
    #[arg(long, value_name = "PATH")]
    pub control_socket: Option<PathBuf>,

    /// Optional file path to emit unified heartbeat JSON each interval.
    #[arg(long, value_name = "FILE")]
    pub heartbeat_out: Option<PathBuf>,

    /// Enable opt-in idle noisy-neighbor micro-canary.
    #[arg(long)]
    pub canary: bool,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Path to the prober TOML configuration file.
    #[arg(long, value_name = "FILE")]
    pub config: PathBuf,

    /// Path to the persisted probe and alert state JSON file.
    #[arg(long, value_name = "FILE")]
    pub state: PathBuf,
}

#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Run a short probe suitable for quick checks.
    #[arg(long)]
    pub quick: bool,

    /// Directory for the scratch 4 KiB fsync probe file.
    #[arg(long, value_name = "DIR")]
    pub scratch_dir: Option<PathBuf>,

    /// Save the measured values as the node baseline in the database.
    #[arg(long)]
    pub save_baseline: bool,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Export Prometheus OpenMetrics text format.
    #[arg(long)]
    pub prometheus: bool,
}

#[derive(Debug, Args)]
pub struct ImportVnstatArgs {
    /// Path to the existing vnstat v2 SQLite database.
    #[arg(value_name = "FILE")]
    pub source: PathBuf,
}

#[derive(Debug, Args)]
pub struct ServiceArgs {
    /// Action to perform: render, install, or remove.
    #[arg(value_name = "ACTION", value_parser = ["render", "install", "remove"])]
    pub action: String,

    /// Target scope: user or system.
    #[arg(long, value_name = "SCOPE", default_value = "user", value_parser = ["user", "system"])]
    pub scope: String,
}

#[derive(Debug, Args)]
pub struct ManArgs {
    /// Optional section or subcommand name to display.
    #[arg(value_name = "SECTION")]
    pub section: Option<String>,

    /// Write directly without invoking a pager.
    #[arg(long)]
    pub no_pager: bool,

    /// Emit troff/man(7) roff source.
    #[arg(long)]
    pub roff: bool,
}
