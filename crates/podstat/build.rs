// SPDX-License-Identifier: 0BSD
//! Emit a reproducible build date for `pod-manual` manpage `.TH` headers.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    if let Ok(epoch) = std::env::var("SOURCE_DATE_EPOCH")
        && let Ok(secs) = epoch.trim().parse::<u64>()
    {
        println!("cargo:rustc-env=PODSTAT_BUILD_EPOCH={secs}");
        return;
    }
    if let Ok(out) = Command::new("git").args(["log", "-1", "--format=%ct", "HEAD"]).output()
        && out.status.success()
        && let Ok(text) = String::from_utf8(out.stdout)
        && let Ok(secs) = text.trim().parse::<u64>()
    {
        println!("cargo:rustc-env=PODSTAT_BUILD_EPOCH={secs}");
        return;
    }
    println!("cargo:rustc-env=PODSTAT_BUILD_EPOCH=1796256000");
}
