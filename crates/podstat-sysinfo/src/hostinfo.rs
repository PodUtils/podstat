// SPDX-License-Identifier: 0BSD
//! Structured hardware, virtualization, storage, network, and runtime inventory (`podstat.info.v1`).

#[path = "hostinfo_tier.rs"]
mod tier;

pub use tier::compute_host_tier;

use crate::{disk, mem, net};
use podstat_schema::SCHEMA_INFO_V1;
#[cfg(target_os = "linux")]
use podstat_schema::hostinfo::CacheInfo;
use podstat_schema::hostinfo::{CpuInfo, HostInfoV1, HostTierScore, MemInfoSummary, RuntimeInventory};
#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Parsed fields from `/proc/cpuinfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCpuInfo {
    pub vendor: String,
    pub model: String,
    pub family: Option<u32>,
    pub model_id: Option<u32>,
    pub stepping: Option<u32>,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub has_hypervisor_flag: bool,
}

/// Parse `/etc/os-release` into a concise distribution label.
pub fn parse_os_release(text: &str) -> Option<String> {
    let mut pretty = None;
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, raw_v)) = trimmed.split_once('=') else {
            continue;
        };
        let val = raw_v.trim().trim_matches('"').trim_matches('\'').to_string();
        match k.trim() {
            "PRETTY_NAME" if !val.is_empty() => pretty = Some(val),
            "NAME" if !val.is_empty() => name = Some(val),
            "VERSION_ID" if !val.is_empty() => version = Some(val),
            _ => {}
        }
    }
    pretty.or_else(|| match (name, version) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n),
        _ => None,
    })
}

/// Parse sysfs CPU cache size strings such as `"32K"`, `"2048K"`, `"16M"`, or `"1G"` into KiB.
pub fn parse_cache_size_kb(text: &str) -> Option<u64> {
    let s = text.trim();
    if let Some(num) = s.strip_suffix(['K', 'k']) {
        return num.trim().parse::<u64>().ok();
    }
    if let Some(num) = s.strip_suffix(['M', 'm']) {
        return num.trim().parse::<u64>().ok().map(|v| v.saturating_mul(1024));
    }
    if let Some(num) = s.strip_suffix(['G', 'g']) {
        return num.trim().parse::<u64>().ok().map(|v| v.saturating_mul(1024 * 1024));
    }
    s.parse::<u64>().ok()
}

/// Parse `/proc/cpuinfo` across x86_64 and aarch64 hosts.
pub fn parse_proc_cpuinfo(text: &str) -> ParsedCpuInfo {
    let mut out = ParsedCpuInfo::default();
    let mut core_pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut cur_phys: Option<u32> = None;
    let mut cur_core: Option<u32> = None;
    let mut arm_impl: Option<String> = None;
    let mut arm_part: Option<String> = None;

    let flush_core = |phys: &mut Option<u32>, core: &mut Option<u32>, set: &mut BTreeSet<(u32, u32)>| {
        if let (Some(p), Some(c)) = (*phys, *core) {
            set.insert((p, c));
        }
        *phys = None;
        *core = None;
    };

    for line in text.lines() {
        if line.trim().is_empty() {
            flush_core(&mut cur_phys, &mut cur_core, &mut core_pairs);
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once(':') else {
            continue;
        };
        let key = raw_k.trim();
        let val = raw_v.trim();
        match key {
            "processor" => out.logical_cores = out.logical_cores.saturating_add(1),
            "vendor_id" if out.vendor.is_empty() => out.vendor = val.to_string(),
            "model name" | "Model Name" | "Hardware" if out.model.is_empty() => {
                out.model = val.to_string();
            }
            "cpu family" if out.family.is_none() => out.family = val.parse::<u32>().ok(),
            "model" if out.model_id.is_none() => out.model_id = val.parse::<u32>().ok(),
            "stepping" if out.stepping.is_none() => out.stepping = val.parse::<u32>().ok(),
            "physical id" => cur_phys = val.parse::<u32>().ok(),
            "core id" => cur_core = val.parse::<u32>().ok(),
            "flags" | "Features" => {
                if val.split_whitespace().any(|f| f == "hypervisor") {
                    out.has_hypervisor_flag = true;
                }
            }
            "CPU implementer" if arm_impl.is_none() => arm_impl = Some(val.to_string()),
            "CPU part" if arm_part.is_none() => arm_part = Some(val.to_string()),
            _ => {}
        }
    }
    flush_core(&mut cur_phys, &mut cur_core, &mut core_pairs);

    if out.vendor.is_empty()
        && let Some(imp) = arm_impl
    {
        out.vendor = match imp.as_str() {
            "0x41" => "ARM".to_string(),
            "0x51" => "Qualcomm".to_string(),
            "0x61" => "Apple".to_string(),
            "0xc0" => "Ampere".to_string(),
            _ => imp,
        };
    }
    if out.model.is_empty()
        && let Some(part) = arm_part
    {
        out.model = format!("ARM part {part}");
    }
    out.physical_cores = if !core_pairs.is_empty() { core_pairs.len() as u32 } else { out.logical_cores };
    out
}

/// Detect container or hypervisor virtualization from markers, cgroup, DMI, and CPU flags.
pub fn detect_virtualization(
    has_hypervisor_flag: bool,
    dmi_values: &[&str],
    cgroup_text: Option<&str>,
    has_dockerenv: bool,
    has_containerenv: bool,
) -> (String, Option<String>) {
    let cg = cgroup_text.unwrap_or("").to_ascii_lowercase();
    if has_dockerenv || cg.contains("docker") {
        return ("docker".to_string(), Some("Docker".to_string()));
    }
    if has_containerenv || cg.contains("libpod") {
        return ("podman".to_string(), Some("Podman".to_string()));
    }
    if cg.contains("incus") {
        return ("incus".to_string(), Some("Incus".to_string()));
    }
    if cg.contains("lxc") {
        return ("lxc".to_string(), Some("LXC".to_string()));
    }
    if cg.contains("kubepods") {
        return ("container".to_string(), Some("Kubernetes".to_string()));
    }

    let joined = dmi_values.join(" ").to_ascii_lowercase();
    let dmi_rules: &[(&str, &str, &str)] = &[
        ("amazon ec2", "kvm", "AWS Nitro"),
        ("google compute", "kvm", "Google Compute Engine"),
        ("hetzner", "kvm", "Hetzner Cloud"),
        ("digitalocean", "kvm", "DigitalOcean"),
        ("kvm", "kvm", "KVM"),
        ("qemu", "qemu", "QEMU"),
        ("vmware", "vmware", "VMware"),
        ("hyper-v", "hyperv", "Microsoft Hyper-V"),
        ("virtual machine", "hyperv", "Microsoft Hyper-V"),
        ("xen", "xen", "Xen"),
        ("virtualbox", "virtualbox", "VirtualBox"),
        ("innotek", "virtualbox", "VirtualBox"),
        ("bhyve", "bhyve", "bhyve"),
        ("parallels", "parallels", "Parallels"),
    ];
    for (needle, virt, vendor) in dmi_rules {
        if joined.contains(needle) {
            return ((*virt).to_string(), Some((*vendor).to_string()));
        }
    }

    if has_hypervisor_flag {
        return ("vm".to_string(), None);
    }
    ("none".to_string(), None)
}

/// Read host uptime in seconds from `/proc/uptime` on Linux (`0.0` elsewhere).
#[cfg(target_os = "linux")]
pub fn read_uptime_s() -> f64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0)
}

#[cfg(not(target_os = "linux"))]
pub fn read_uptime_s() -> f64 {
    0.0
}

#[cfg(target_os = "linux")]
fn read_trimmed(path: &str) -> Option<String> {
    let s = fs::read_to_string(path).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

#[cfg(target_os = "linux")]
fn collect_caches() -> Vec<CacheInfo> {
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu/cpu0/cache") else {
        return Vec::new();
    };
    let mut caches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("index") {
            continue;
        }
        let dir = entry.path();
        let level = fs::read_to_string(dir.join("level")).ok().and_then(|s| s.trim().parse::<u8>().ok());
        let kind = fs::read_to_string(dir.join("type")).ok().map(|s| s.trim().to_string());
        let size_kb = fs::read_to_string(dir.join("size")).ok().and_then(|s| parse_cache_size_kb(&s));
        if let (Some(level), Some(kind), Some(size_kb)) = (level, kind, size_kb) {
            caches.push(CacheInfo { level, kind, size_kb });
        }
    }
    caches.sort_by(|a, b| a.level.cmp(&b.level).then_with(|| a.kind.cmp(&b.kind)));
    caches
}

#[cfg(target_os = "linux")]
fn collect_mitigations() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu/vulnerabilities") else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(val) = fs::read_to_string(entry.path()) {
            map.insert(name, val.trim().to_string());
        }
    }
    map
}

#[cfg(target_os = "linux")]
fn collect_cpu_info() -> CpuInfo {
    let parsed = fs::read_to_string("/proc/cpuinfo").map(|s| parse_proc_cpuinfo(&s)).unwrap_or_default();
    let fallback_cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let logical_cores = if parsed.logical_cores > 0 { parsed.logical_cores } else { fallback_cores };
    let physical_cores = if parsed.physical_cores > 0 { parsed.physical_cores } else { logical_cores };

    let dmi_owned: Vec<String> =
        ["/sys/class/dmi/id/sys_vendor", "/sys/class/dmi/id/product_name", "/sys/class/dmi/id/bios_vendor"]
            .iter()
            .filter_map(|p| read_trimmed(p))
            .collect();
    let dmi_refs: Vec<&str> = dmi_owned.iter().map(String::as_str).collect();
    let cgroup_text = read_trimmed("/proc/1/cgroup").or_else(|| read_trimmed("/proc/self/cgroup"));
    let (virtualization, hypervisor_vendor) = detect_virtualization(
        parsed.has_hypervisor_flag,
        &dmi_refs,
        cgroup_text.as_deref(),
        Path::new("/.dockerenv").exists(),
        Path::new("/run/.containerenv").exists(),
    );

    CpuInfo {
        vendor: if parsed.vendor.is_empty() { "unknown".to_string() } else { parsed.vendor },
        model: if parsed.model.is_empty() { "unknown".to_string() } else { parsed.model },
        family: parsed.family,
        model_id: parsed.model_id,
        stepping: parsed.stepping,
        physical_cores,
        logical_cores,
        caches: collect_caches(),
        virtualization,
        hypervisor_vendor,
        kvm_available: Path::new("/dev/kvm").exists(),
        mitigations: collect_mitigations(),
    }
}

#[cfg(not(target_os = "linux"))]
fn collect_cpu_info() -> CpuInfo {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    CpuInfo {
        vendor: "unknown".to_string(),
        model: "unknown".to_string(),
        physical_cores: cores,
        logical_cores: cores,
        virtualization: "unknown".to_string(),
        ..CpuInfo::default()
    }
}

#[cfg(target_os = "linux")]
fn collect_runtimes() -> RuntimeInventory {
    let any_exists = |paths: &[&str]| paths.iter().any(|p| Path::new(p).exists());
    RuntimeInventory {
        docker: any_exists(&["/var/run/docker.sock", "/run/docker.sock", "/usr/bin/docker"]),
        podman: any_exists(&["/run/podman/podman.sock", "/usr/bin/podman"]),
        incus: any_exists(&["/var/lib/incus/unix.socket", "/usr/bin/incus"]),
        podvm: any_exists(&["/run/podvm", "/usr/local/bin/podvm", "/usr/bin/podvm"]),
        systemd: Path::new("/run/systemd/system").exists(),
    }
}

#[cfg(not(target_os = "linux"))]
fn collect_runtimes() -> RuntimeInventory {
    RuntimeInventory::default()
}

/// Collect complete read-only structured host inventory (`podstat.info.v1`) without subprocesses.
pub fn collect_host_info() -> HostInfoV1 {
    let collected_at_s = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);

    #[cfg(target_os = "linux")]
    let (hostname, os, kernel) = (
        read_trimmed("/proc/sys/kernel/hostname").unwrap_or_else(|| "unknown".to_string()),
        fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| parse_os_release(&s))
            .unwrap_or_else(|| "linux".to_string()),
        read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".to_string()),
    );
    #[cfg(not(target_os = "linux"))]
    let (hostname, os, kernel) = ("unknown".to_string(), std::env::consts::OS.to_string(), "unknown".to_string());

    let raw_mem = mem::read_proc_meminfo().unwrap_or_default();
    let zswap = mem::read_zswap_sysfs();
    let memory = MemInfoSummary {
        total_mib: raw_mem.total_bytes / (1024 * 1024),
        swap_mib: raw_mem.swap_total_bytes / (1024 * 1024),
        zswap_enabled: zswap.as_ref().is_some_and(|z| z.enabled),
        zswap_compressor: zswap.and_then(|z| z.compressor),
    };
    let mounts = disk::collect_mounts();
    let storage = disk::collect_block_devices(&mounts);

    let mut info = HostInfoV1 {
        schema: SCHEMA_INFO_V1.to_string(),
        collected_at_s,
        hostname,
        os,
        kernel,
        arch: std::env::consts::ARCH.to_string(),
        uptime_s: read_uptime_s(),
        cpu: collect_cpu_info(),
        memory,
        storage,
        mounts,
        network: net::collect_network_host_info(),
        runtimes: collect_runtimes(),
        tier: HostTierScore::default(),
    };
    info.tier = compute_host_tier(&info);
    info
}

#[cfg(test)]
#[path = "hostinfo_tests.rs"]
mod tests;
