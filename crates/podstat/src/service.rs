// SPDX-License-Identifier: 0BSD
//! Hardened background service definition rendering, install, and removal via `pod-unit`.

use crate::cli::ServiceArgs;
use pod_unit::install::{Places, Removed, System, SystemPlaces};
use pod_unit::{Scope, Stop, Unit};
use serde_json::json;
use std::path::{Path, PathBuf};

const SERVICE_NAME: &str = "podstat";
const SERVICE_MARK: &str = "podstat service";
const SERVICE_DESC: &str = "PodUtils host telemetry daemon";

/// Construct the hardened `pod_unit::Unit` for `podstat daemon`.
pub fn build_service_unit(scope_str: &str, program: &Path, db_path: &Path) -> Result<Unit, String> {
    let mut unit = Unit::new(SERVICE_NAME, program, SERVICE_MARK);
    unit.description = SERVICE_DESC.to_string();
    unit.label = Some("dev.podutils.podstat".to_string());
    unit.args = vec!["daemon".to_string(), "--db".to_string(), db_path.display().to_string()];
    unit.stop = Stop { drain: true, timeout_s: Some(30) };

    unit.hardening
        .family("AF_NETLINK", "read Linux interface counters and addresses via netlink")
        .map_err(|e| format!("configure unit hardening failed: {e}"))?;

    match scope_str {
        "user" => {
            unit.scope = Scope::User;
        }
        "system" => {
            unit = unit.system(None);
            unit.state_dir = Some("podstat".to_string());
            unit.hardening
                .relax("ProtectKernelLogs", "watch /dev/kmsg for kernel stalls and OOM kills")
                .map_err(|e| format!("relax unit hardening failed: {e}"))?;
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
                && parent != Path::new("/var/lib/podstat")
                && parent.is_absolute()
            {
                unit.hardening.write.push(parent.to_path_buf());
            }
        }
        other => {
            return Err(format!("invalid service scope {other:?}: expected user or system"));
        }
    }

    unit.check().map_err(|e| format!("invalid service unit: {e}"))?;
    Ok(unit)
}

/// Execute `podstat service render|install|remove`.
pub fn run_service(args: &ServiceArgs, db_path: &Path, json_out: bool) -> Result<(), String> {
    let program = current_exe_abs()?;
    let unit = build_service_unit(&args.scope, &program, db_path)?;

    match args.action.as_str() {
        "render" => {
            let rendered = pod_unit::systemd::render(&unit).map_err(|e| format!("render systemd unit failed: {e}"))?;
            if json_out {
                let doc = json!({
                    "action": "render",
                    "scope": args.scope,
                    "file": pod_unit::systemd::file_name(&unit),
                    "unit": rendered,
                });
                println!("{}", serde_json::to_string_pretty(&doc).map_err(|e| format!("json serialize: {e}"))?);
            } else {
                print!("{rendered}");
            }
            Ok(())
        }
        "install" => install_service(&unit, &args.scope, db_path, json_out),
        "remove" => remove_service(&unit, &args.scope, db_path, json_out),
        other => Err(format!("unsupported service action {other:?}")),
    }
}

fn install_service(unit: &Unit, scope: &str, db_path: &Path, json_out: bool) -> Result<(), String> {
    let host = System::default();
    let (form_name, lines) = match scope {
        "user" => {
            let places = user_places(db_path)?;
            let form = pod_unit::install::probe(&host, &places)
                .map_err(|e| format!("probe user service manager failed: {e}"))?;
            let lines = pod_unit::install::install(unit, form, &places, &host)
                .map_err(|e| format!("install user service failed: {e}"))?;
            (form.name(), lines)
        }
        "system" => {
            let places = SystemPlaces::default();
            let form = pod_unit::install::probe_system(&host)
                .map_err(|e| format!("probe system service manager failed: {e}"))?;
            let lines = pod_unit::install::install_system(unit, form, &places, &host)
                .map_err(|e| format!("install system service failed: {e}"))?;
            (form.name(), lines)
        }
        other => return Err(format!("invalid service scope {other:?}")),
    };

    if json_out {
        let doc = json!({
            "action": "install",
            "scope": scope,
            "form": form_name,
            "steps": lines,
        });
        println!("{}", serde_json::to_string_pretty(&doc).map_err(|e| format!("json serialize: {e}"))?);
    } else {
        for line in &lines {
            println!("{line}");
        }
    }
    Ok(())
}

fn remove_service(unit: &Unit, scope: &str, db_path: &Path, json_out: bool) -> Result<(), String> {
    let host = System::default();
    let (form_name, removed) = match scope {
        "user" => {
            let places = user_places(db_path)?;
            let form = pod_unit::install::probe(&host, &places)
                .map_err(|e| format!("probe user service manager failed: {e}"))?;
            let removed = pod_unit::install::remove(unit, form, &places, &host)
                .map_err(|e| format!("remove user service failed: {e}"))?;
            (form.name(), removed)
        }
        "system" => {
            let places = SystemPlaces::default();
            let form = pod_unit::install::probe_system(&host)
                .map_err(|e| format!("probe system service manager failed: {e}"))?;
            let removed = pod_unit::install::remove_system(unit, form, &places, &host)
                .map_err(|e| format!("remove system service failed: {e}"))?;
            (form.name(), removed)
        }
        other => return Err(format!("invalid service scope {other:?}")),
    };

    let (removed_any, steps) = match removed {
        Removed::Nothing => (false, vec!["no installed podstat service found".to_string()]),
        Removed::Done(lines) => (true, lines),
    };

    if json_out {
        let doc = json!({
            "action": "remove",
            "scope": scope,
            "form": form_name,
            "removed": removed_any,
            "steps": steps,
        });
        println!("{}", serde_json::to_string_pretty(&doc).map_err(|e| format!("json serialize: {e}"))?);
    } else {
        for line in &steps {
            println!("{line}");
        }
    }
    Ok(())
}

fn current_exe_abs() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable failed: {e}"))?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn user_places(db_path: &Path) -> Result<Places, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "cannot determine user home directory ($HOME is unset)".to_string())?;
    let scratch = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(unix)]
    let uid = pod_core::files::euid();
    #[cfg(not(unix))]
    let uid = 0;
    let windows_user = std::env::var("USERNAME").unwrap_or_default();
    Ok(Places::of_home(&home, &scratch, uid, &windows_user))
}
