// SPDX-License-Identifier: 0BSD
//! Single-source CLI manual for `podstat` built with `pod-manual`.

use clap::CommandFactory;
use pod_manual::{Example, Exit, Facts, Group, Manual, Var, VarGroup};

use crate::cli::Cli;

const DESCRIPTION: &[&str] = &[
    "podstat is a static host telemetry daemon, vnstat and sysstat replacement, and dual-clock outside prober.",
    "Run podstat with no subcommand to print a summary of network, CPU steal, PSI, disk I/O, and kernel health.",
    "Run podstat daemon to collect counters into a bounded SQLite WAL database, watch kernel stalls, emit heartbeats, and serve local snapshot queries.",
    "Run podstat run to probe HTTPS endpoints and node reachability from external vantage points, evaluate heartbeat silence and progress stalls, and deliver deduplicated alerts.",
];

fn s(text: &str) -> String {
    text.to_string()
}

pub fn exit_codes() -> Vec<Exit> {
    let mut exits = vec![
        Exit::new(0, "ok", "Command succeeded with all checks healthy."),
        Exit::new(1, "failed", "One or more probes, thresholds, or runtime operations failed."),
    ];
    exits.extend(pod_manual::facts::failure_classes());
    exits
}

pub fn manual() -> Manual {
    let mut m = pod_manual::clap::read(Cli::command()).with_help_flags();
    m.version = env!("CARGO_PKG_VERSION").to_string();
    let epoch =
        option_env!("SOURCE_DATE_EPOCH").or(option_env!("PODSTAT_BUILD_EPOCH")).and_then(|v| v.trim().parse().ok());
    m.date = epoch.map(pod_manual::model::date_of).unwrap_or_else(|| s("2026-12-03"));
    m.description = DESCRIPTION.iter().map(|p| s(p)).collect();
    m.facts = Facts {
        variables: vec![
            VarGroup {
                name: s("Configuration"),
                vars: vec![Var::reads(&["PODSTAT_DB"], "Override the default SQLite database path.")],
            },
            pod_manual::pager::variables(),
        ],
        exits: exit_codes(),
        files: Vec::new(),
        config: Vec::new(),
        tables: Vec::new(),
    };
    let ex = |command: &str, meaning: &str| Example { command: s(command), meaning: s(meaning) };
    m.examples = vec![
        ex("podstat", "Print the host telemetry summary."),
        ex("podstat --net --json", "Print network rollups as JSON."),
        ex("podstat --cpu", "Print CPU steal, scheduling delay, and PSI metrics."),
        ex("podstat bench --quick", "Run a quick noisy-neighbor and latency check."),
        ex("podstat info --json", "Print structured hardware and runtime inventory."),
        ex("podstat daemon --interval 10", "Run the low-footprint telemetry daemon."),
        ex("podstat run --config probe.toml --state state.json --json", "Run outside probes and evaluate heartbeats."),
        ex("podstat man --no-pager", "Print the full manual without a pager."),
    ];
    m.see_also = vec![s("https://github.com/PodUtils/podstat")];
    if let Some(root) = m.commands.iter_mut().find(|c| c.path.is_empty()) {
        root.lead = vec![
            ex("podstat", "Show host telemetry summary."),
            ex("podstat info --json", "Show hardware and storage inventory."),
            ex("podstat daemon", "Run the background collector."),
        ];
        let grp = |title: &str, cmds: &[&str]| Group { title: s(title), commands: cmds.iter().map(|c| s(c)).collect() };
        root.groups = vec![
            grp("Collect and monitor", &["daemon", "alerts", "export", "import-vnstat", "service"]),
            grp("Inspect and benchmark", &["info", "bench"]),
            grp("Probe from outside", &["run"]),
            grp("Read the manual", &["man"]),
        ];
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use pod_manual::{Code, check};

    #[test]
    fn manual_passes_all_mechanical_checks() {
        let m = manual();
        check::assert_none(check::model(&m));
        check::assert_none(check::texts(&m));
        check::assert_none(check::help(&m));
        check::assert_none(check::flags(&m, pod_manual::clap::parser(Cli::command())));
        let codes: Vec<i32> = exit_codes()
            .into_iter()
            .filter_map(|e| match e.code {
                Code::Value(v) => Some(v),
                _ => None,
            })
            .collect();
        check::assert_none(check::exit_codes(&m, &codes));
    }
}
