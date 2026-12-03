// SPDX-License-Identifier: 0BSD
//! Main entrypoint for `podstat` (supports `podstatd` multicall alias).

mod cli;
mod manual;

use clap::Parser;
use cli::{Cli, Command};
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let argv0 = raw_args.first().map(String::as_str).unwrap_or("podstat");
    let is_podstatd = std::path::Path::new(argv0).file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "podstatd");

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
        _ => {
            let _ = writeln!(std::io::stderr(), "podstat: command not implemented in bootstrap");
            ExitCode::from(80)
        }
    }
}
