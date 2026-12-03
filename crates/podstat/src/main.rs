// SPDX-License-Identifier: 0BSD
//! Main entrypoint for `podstat` (supports `podstatd` multicall alias).

mod cli;
mod control;
mod daemon;
mod daemon_flush;
mod export;
mod manual;
mod paths;
mod render;
mod render_extra;
mod render_sys;
mod service;
mod views;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_audit;

use clap::Parser;
use cli::{BenchArgs, Cli, Command, ExportArgs, ImportVnstatArgs, RunArgs};
use podstat_bench::{BenchOptions, CanaryBaseline, IdleCanaryConfig, run_bench};
use podstat_probe::{ProbeConfig, run_probe_cycle};
use podstat_store::{Store, import_vnstat_db};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let argv0 = raw_args.first().map_or("podstat", String::as_str);
    let is_podstatd = Path::new(argv0).file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "podstatd");

    let mut args: Vec<String> = raw_args.into_iter().skip(1).collect();
    if is_podstatd
        && args.first().map(String::as_str) != Some("daemon")
        && !args.iter().any(|a| a == "--help" || a == "-h" || a == "--version" || a == "-V")
    {
        args.insert(0, "daemon".to_string());
    }

    let m = manual::manual();
    if let Some(req) = pod_manual::help::request(&m, &args) {
        match pod_manual::help::answer(&m, &req) {
            Ok(text) => {
                let _ = std::io::stdout().write_all(text.as_bytes());
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                let _ = writeln!(std::io::stderr(), "{err}");
                return ExitCode::from(64);
            }
        }
    }

    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push("podstat".to_string());
    argv.extend(args);
    let cli = match Cli::try_parse_from(argv) {
        Ok(c) => c,
        Err(err) => {
            let code = if err.exit_code() == 0 { 0 } else { 64 };
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    match cli.command {
        None => {
            let db_path = paths::resolve_db_path_for_read(cli.db.as_deref());
            finish(views::run_view(&cli, &db_path))
        }
        Some(Command::Daemon(ref daemon_args)) => {
            let db_path = paths::resolve_db_path(cli.db.as_deref());
            finish(daemon::run_daemon(&db_path, daemon_args, cli.json))
        }
        Some(Command::Run(ref run_args)) => run_probe_cmd(run_args, cli.json),
        Some(Command::Bench(ref bench_args)) => {
            let db_path = if bench_args.save_baseline {
                paths::resolve_db_path(cli.db.as_deref())
            } else {
                paths::resolve_db_path_for_read(cli.db.as_deref())
            };
            finish(run_bench_cmd(&db_path, bench_args, cli.json))
        }
        Some(Command::Info) => finish(run_info_cmd(cli.json)),
        Some(Command::Export(ref export_args)) => {
            let db_path = paths::resolve_db_path_for_read(cli.db.as_deref());
            finish(run_export_cmd(&db_path, export_args, cli.json))
        }
        Some(Command::ImportVnstat(ref import_args)) => {
            let db_path = paths::resolve_db_path(cli.db.as_deref());
            finish(run_import_cmd(&db_path, import_args, cli.json))
        }
        Some(Command::Alerts) => {
            let db_path = paths::resolve_db_path_for_read(cli.db.as_deref());
            finish(run_alerts_cmd(&db_path, cli.json))
        }
        Some(Command::Service(ref service_args)) => {
            let db_path = paths::resolve_db_path(cli.db.as_deref());
            finish(service::run_service(service_args, &db_path, cli.json))
        }
        Some(Command::Man(man_args)) => {
            let req = pod_manual::Request {
                section: man_args.section,
                no_pager: man_args.no_pager,
                roff: man_args.roff,
                json: cli.json,
            };
            let tty = pod_manual::pager::Tty::probed();
            let mut stdin = std::io::stdin().lock();
            let mut stdout = std::io::stdout();
            let mut stderr = std::io::stderr();
            match pod_manual::run(&m, &req, tty, &mut stdin, &mut stdout, &mut stderr) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    let _ = writeln!(stderr, "{err}");
                    ExitCode::from(64)
                }
            }
        }
    }
}

fn finish(res: Result<(), String>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "podstat: {err}");
            ExitCode::from(1)
        }
    }
}

fn run_probe_cmd(args: &RunArgs, json_out: bool) -> ExitCode {
    let cfg = match ProbeConfig::load_from_file(&args.config) {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "podstat: {err}");
            return ExitCode::from(1);
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "podstat: init async runtime failed: {err}");
            return ExitCode::from(1);
        }
    };
    let now_s = paths::now_unix_s();
    match rt.block_on(run_probe_cycle(&cfg, &args.state, now_s)) {
        Ok(report) => {
            if json_out {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        let _ = writeln!(std::io::stderr(), "podstat: json serialize: {err}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                print!("{}", render_extra::render_probe_report_text(&report));
            }
            if report.ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "podstat: {err}");
            ExitCode::from(1)
        }
    }
}

fn run_bench_cmd(db_path: &Path, args: &BenchArgs, json_out: bool) -> Result<(), String> {
    let mut opts = if args.quick { BenchOptions::quick() } else { BenchOptions::full() };
    opts.scratch_dir = args.scratch_dir.clone();

    let existing_baseline = views::open_store_if_exists(db_path)?
        .and_then(|st| st.load_baseline().ok().flatten())
        .map(|b| CanaryBaseline { ops_per_sec: b.ops_per_sec, mem_p50_ns: b.mem_p50_ns, fsync_p50_ms: b.fsync_p50_ms });

    let cfg = IdleCanaryConfig::default();
    let report = run_bench(&opts, existing_baseline.as_ref(), &cfg);

    if args.save_baseline {
        let mut store = Store::open(db_path).map_err(|e| format!("open db {}: {e}", db_path.display()))?;
        let base = CanaryBaseline::from_report(&report);
        store
            .save_baseline(paths::now_unix_s(), base.ops_per_sec, base.mem_p50_ns, base.fsync_p50_ms)
            .map_err(|e| format!("save baseline: {e}"))?;
    }

    if json_out {
        let text = serde_json::to_string_pretty(&report).map_err(|e| format!("json serialize: {e}"))?;
        println!("{text}");
    } else {
        print!("{}", render_extra::render_bench_text(&report, args.save_baseline));
    }
    Ok(())
}

fn run_info_cmd(json_out: bool) -> Result<(), String> {
    let info = podstat_sysinfo::hostinfo::collect_host_info();
    if json_out {
        let text = serde_json::to_string_pretty(&info).map_err(|e| format!("json serialize: {e}"))?;
        println!("{text}");
    } else {
        print!("{}", render_extra::render_info_text(&info));
    }
    Ok(())
}

fn run_export_cmd(db_path: &Path, args: &ExportArgs, json_out: bool) -> Result<(), String> {
    let mut frame = views::collect_live_frame(250);
    let store = views::open_store_if_exists(db_path)?;
    if json_out && !args.prometheus {
        if let Some(st) = &store
            && let Ok(db_alerts) = st.query_alerts()
        {
            let active: Vec<_> = db_alerts.into_iter().filter(|a| a.active).collect();
            if !active.is_empty() {
                frame.health.degraded = true;
                frame.health.active_alerts = active;
            }
        }
        let text = serde_json::to_string_pretty(&frame).map_err(|e| format!("json serialize: {e}"))?;
        println!("{text}");
    } else {
        print!("{}", export::render_openmetrics(&frame, store.as_ref()));
    }
    Ok(())
}

fn run_import_cmd(db_path: &Path, args: &ImportVnstatArgs, json_out: bool) -> Result<(), String> {
    let mut store = Store::open(db_path).map_err(|e| format!("open db {}: {e}", db_path.display()))?;
    let report = import_vnstat_db(&mut store, &args.source)
        .map_err(|e| format!("import vnstat {}: {e}", args.source.display()))?;
    if json_out {
        let text = serde_json::to_string_pretty(&report).map_err(|e| format!("json serialize: {e}"))?;
        println!("{text}");
    } else {
        print!("{}", render_extra::render_import_text(&report, &args.source));
    }
    Ok(())
}

fn run_alerts_cmd(db_path: &Path, json_out: bool) -> Result<(), String> {
    let alerts = match views::open_store_if_exists(db_path)? {
        Some(st) => st.query_alerts().map_err(|e| format!("query alerts: {e}"))?,
        None => Vec::new(),
    };
    if json_out {
        let text = serde_json::to_string_pretty(&alerts).map_err(|e| format!("json serialize: {e}"))?;
        println!("{text}");
    } else {
        print!("{}", render_extra::render_alerts_text(&alerts));
    }
    Ok(())
}
