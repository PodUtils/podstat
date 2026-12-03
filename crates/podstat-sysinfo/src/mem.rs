// SPDX-License-Identifier: 0BSD
//! Memory (`/proc/meminfo`), VM activity (`/proc/vmstat`), and privilege-safe zswap telemetry.

use podstat_schema::telemetry::{MemSample, ZswapSample};
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Raw byte values parsed from `/proc/meminfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawMemInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub dirty_bytes: u64,
    pub writeback_bytes: u64,
    pub slab_bytes: u64,
    pub page_tables_bytes: u64,
}

/// Raw cumulative counters parsed from `/proc/vmstat`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawVmStat {
    pub pswpin: u64,
    pub pswpout: u64,
    pub pgmajfault: u64,
    pub oom_kill: u64,
    pub zswpin: u64,
    pub zswpout: u64,
}

/// zswap sysfs and optional debugfs snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZswapSysfs {
    pub enabled: bool,
    pub compressor: Option<String>,
    pub pool_total_size_bytes: Option<u64>,
    pub stored_pages: Option<u64>,
}

/// Parse `/proc/meminfo` (kB values converted to bytes, with fallback if `MemAvailable` is absent).
pub fn parse_proc_meminfo(text: &str) -> RawMemInfo {
    let mut out = RawMemInfo::default();
    let mut saw_available = false;
    let mut mem_free = 0u64;
    let mut buffers = 0u64;
    let mut cached = 0u64;

    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val_kb) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let bytes = val_kb.saturating_mul(1024);
        match key.trim() {
            "MemTotal" => out.total_bytes = bytes,
            "MemAvailable" => {
                out.available_bytes = bytes;
                saw_available = true;
            }
            "MemFree" => mem_free = bytes,
            "Buffers" => buffers = bytes,
            "Cached" => cached = bytes,
            "SwapTotal" => out.swap_total_bytes = bytes,
            "SwapFree" => out.swap_free_bytes = bytes,
            "Dirty" => out.dirty_bytes = bytes,
            "Writeback" => out.writeback_bytes = bytes,
            "Slab" => out.slab_bytes = bytes,
            "PageTables" => out.page_tables_bytes = bytes,
            _ => {}
        }
    }
    if !saw_available {
        out.available_bytes = mem_free.saturating_add(buffers).saturating_add(cached);
    }
    out
}

/// Parse `/proc/vmstat` swap, page-fault, OOM, and zswap counters.
pub fn parse_proc_vmstat(text: &str) -> RawVmStat {
    let mut out = RawVmStat::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "pswpin" => out.pswpin = val,
            "pswpout" => out.pswpout = val,
            "pgmajfault" => out.pgmajfault = val,
            "oom_kill" => out.oom_kill = val,
            "zswpin" => out.zswpin = val,
            "zswpout" => out.zswpout = val,
            _ => {}
        }
    }
    out
}

fn system_page_size() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if size > 0 {
            return size as u64;
        }
    }
    4096
}

fn build_zswap_sample_with_page_size(
    sysfs: &ZswapSysfs,
    prev_vm: Option<&RawVmStat>,
    curr_vm: &RawVmStat,
    page_size: u64,
) -> ZswapSample {
    let page_bytes = page_size.max(1) as f64;
    let compression_ratio = match (sysfs.stored_pages, sysfs.pool_total_size_bytes) {
        (Some(pages), Some(pool)) if pool > 0 => Some((pages as f64 * page_bytes) / pool as f64),
        _ => None,
    };
    let (zswpin_delta, zswpout_delta) = match prev_vm {
        Some(prev) => (curr_vm.zswpin.saturating_sub(prev.zswpin), curr_vm.zswpout.saturating_sub(prev.zswpout)),
        None => (0, 0),
    };
    ZswapSample {
        enabled: sysfs.enabled,
        compressor: sysfs.compressor.clone(),
        pool_total_size_bytes: sysfs.pool_total_size_bytes,
        stored_pages: sysfs.stored_pages,
        compression_ratio,
        zswpin_delta,
        zswpout_delta,
    }
}

/// Build a `ZswapSample` from sysfs/debugfs values and `vmstat` deltas.
pub fn build_zswap_sample(sysfs: &ZswapSysfs, prev_vm: Option<&RawVmStat>, curr_vm: &RawVmStat) -> ZswapSample {
    build_zswap_sample_with_page_size(sysfs, prev_vm, curr_vm, system_page_size())
}

/// Read zswap parameters from sysfs (world-readable) and pool stats from debugfs when permitted.
#[cfg(target_os = "linux")]
pub fn read_zswap_sysfs() -> Option<ZswapSysfs> {
    let params = Path::new("/sys/module/zswap/parameters");
    if !params.exists() {
        return None;
    }
    let enabled =
        fs::read_to_string(params.join("enabled")).ok().is_some_and(|s| matches!(s.trim(), "Y" | "y" | "1" | "true"));
    let compressor =
        fs::read_to_string(params.join("compressor")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    // debugfs requires privileges on most hosts; missing or EACCES leaves fields as None.
    let pool_total_size_bytes =
        fs::read_to_string("/sys/kernel/debug/zswap/pool_total_size").ok().and_then(|s| s.trim().parse::<u64>().ok());
    let stored_pages =
        fs::read_to_string("/sys/kernel/debug/zswap/stored_pages").ok().and_then(|s| s.trim().parse::<u64>().ok());

    Some(ZswapSysfs { enabled, compressor, pool_total_size_bytes, stored_pages })
}

#[cfg(not(target_os = "linux"))]
pub fn read_zswap_sysfs() -> Option<ZswapSysfs> {
    None
}

/// Collect zswap telemetry combining sysfs, optional debugfs, and `vmstat` deltas.
pub fn collect_zswap(prev_vm: Option<&RawVmStat>, curr_vm: &RawVmStat) -> Option<ZswapSample> {
    let sysfs = read_zswap_sysfs()?;
    Some(build_zswap_sample(&sysfs, prev_vm, curr_vm))
}

/// Combine `RawMemInfo`, `RawVmStat` deltas, and optional `ZswapSample` into a `MemSample`.
pub fn compute_mem_sample(
    mem: &RawMemInfo,
    prev_vm: Option<&RawVmStat>,
    curr_vm: &RawVmStat,
    dt_s: f64,
    zswap: Option<ZswapSample>,
) -> MemSample {
    let (pswpin_per_s, pswpout_per_s, pgmajfault_per_s, oom_kill_delta) = match prev_vm {
        Some(prev) if dt_s > 0.0 => (
            curr_vm.pswpin.saturating_sub(prev.pswpin) as f64 / dt_s,
            curr_vm.pswpout.saturating_sub(prev.pswpout) as f64 / dt_s,
            curr_vm.pgmajfault.saturating_sub(prev.pgmajfault) as f64 / dt_s,
            curr_vm.oom_kill.saturating_sub(prev.oom_kill),
        ),
        Some(prev) => (0.0, 0.0, 0.0, curr_vm.oom_kill.saturating_sub(prev.oom_kill)),
        None => (0.0, 0.0, 0.0, 0),
    };
    MemSample {
        total_bytes: mem.total_bytes,
        available_bytes: mem.available_bytes,
        used_bytes: mem.total_bytes.saturating_sub(mem.available_bytes),
        swap_total_bytes: mem.swap_total_bytes,
        swap_free_bytes: mem.swap_free_bytes,
        dirty_bytes: mem.dirty_bytes,
        writeback_bytes: mem.writeback_bytes,
        slab_bytes: mem.slab_bytes,
        page_tables_bytes: mem.page_tables_bytes,
        pswpin_per_s,
        pswpout_per_s,
        pgmajfault_per_s,
        oom_kill_delta,
        zswap,
    }
}

/// Read `/proc/meminfo` on Linux.
#[cfg(target_os = "linux")]
pub fn read_proc_meminfo() -> io::Result<RawMemInfo> {
    let text = fs::read_to_string("/proc/meminfo")?;
    Ok(parse_proc_meminfo(&text))
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_meminfo() -> io::Result<RawMemInfo> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "meminfo requires linux"))
}

/// Read `/proc/vmstat` on Linux.
#[cfg(target_os = "linux")]
pub fn read_proc_vmstat() -> io::Result<RawVmStat> {
    let text = fs::read_to_string("/proc/vmstat")?;
    Ok(parse_proc_vmstat(&text))
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_vmstat() -> io::Result<RawVmStat> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "vmstat requires linux"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_and_vmstat_deltas() {
        let meminfo_txt = "\
MemTotal:        4000000 kB
MemFree:          500000 kB
MemAvailable:    2500000 kB
SwapTotal:       2000000 kB
SwapFree:        1500000 kB
Dirty:              4096 kB
Writeback:           512 kB
Slab:             200000 kB
PageTables:        32768 kB
";
        let mem = parse_proc_meminfo(meminfo_txt);
        assert_eq!(mem.total_bytes, 4_000_000 * 1024);
        assert_eq!(mem.available_bytes, 2_500_000 * 1024);
        assert_eq!(mem.dirty_bytes, 4096 * 1024);
        assert_eq!(mem.page_tables_bytes, 32_768 * 1024);

        let vm_prev = parse_proc_vmstat("pswpin 100\npswpout 200\npgmajfault 50\noom_kill 0\nzswpin 10\nzswpout 20\n");
        let vm_curr = parse_proc_vmstat("pswpin 110\npswpout 230\npgmajfault 70\noom_kill 1\nzswpin 14\nzswpout 28\n");

        let sample = compute_mem_sample(&mem, Some(&vm_prev), &vm_curr, 2.0, None);
        assert_eq!(sample.used_bytes, 1_500_000 * 1024);
        assert!((sample.pswpin_per_s - 5.0).abs() < 1e-6);
        assert!((sample.pswpout_per_s - 15.0).abs() < 1e-6);
        assert!((sample.pgmajfault_per_s - 10.0).abs() < 1e-6);
        assert_eq!(sample.oom_kill_delta, 1);
    }

    #[test]
    fn zswap_privileged_and_unprivileged_modes() {
        let prev = RawVmStat { zswpin: 5, zswpout: 10, ..RawVmStat::default() };
        let curr = RawVmStat { zswpin: 9, zswpout: 22, ..RawVmStat::default() };

        let priv_sysfs = ZswapSysfs {
            enabled: true,
            compressor: Some("zstd".into()),
            pool_total_size_bytes: Some(2 * 1024 * 1024),
            stored_pages: Some(1536),
        };
        let s_priv = build_zswap_sample(&priv_sysfs, Some(&prev), &curr);
        let expected_ratio = (1536.0 * (system_page_size() as f64)) / ((2 * 1024 * 1024) as f64);
        assert!(s_priv.enabled);
        assert_eq!(s_priv.compressor.as_deref(), Some("zstd"));
        assert!((s_priv.compression_ratio.expect("ratio") - expected_ratio).abs() < 1e-6);
        assert_eq!(s_priv.zswpin_delta, 4);
        assert_eq!(s_priv.zswpout_delta, 12);

        let s_4k = build_zswap_sample_with_page_size(&priv_sysfs, Some(&prev), &curr, 4096);
        assert!((s_4k.compression_ratio.expect("4k ratio") - 3.0).abs() < 1e-6);
        let s_64k = build_zswap_sample_with_page_size(&priv_sysfs, Some(&prev), &curr, 65_536);
        assert!((s_64k.compression_ratio.expect("64k ratio") - 48.0).abs() < 1e-6);

        let unpriv_sysfs = ZswapSysfs {
            enabled: true,
            compressor: Some("lz4".into()),
            pool_total_size_bytes: None,
            stored_pages: None,
        };
        let s_unpriv = build_zswap_sample(&unpriv_sysfs, Some(&prev), &curr);
        assert!(s_unpriv.enabled);
        assert!(s_unpriv.pool_total_size_bytes.is_none());
        assert!(s_unpriv.stored_pages.is_none());
        assert!(s_unpriv.compression_ratio.is_none());
        assert_eq!(s_unpriv.zswpout_delta, 12);
    }
}
