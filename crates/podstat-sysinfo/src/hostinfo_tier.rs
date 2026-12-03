// SPDX-License-Identifier: 0BSD
//! Deterministic hardware capability scoring and host tier classification.

use podstat_schema::hostinfo::{HostInfoV1, HostTierScore};

/// Compute a deterministic host hardware capability score (`0..=1000`) and tier label.
pub fn compute_host_tier(info: &HostInfoV1) -> HostTierScore {
    let mut notes = Vec::new();
    let cores = info.cpu.physical_cores.max(info.cpu.logical_cores).max(1);
    let cpu_pts: u32 = match cores {
        32.. => 300,
        16..=31 => 250,
        8..=15 => 200,
        4..=7 => 140,
        2..=3 => 80,
        _ => {
            notes.push("single vCPU host".to_string());
            35
        }
    };

    let mib = info.memory.total_mib;
    let mem_pts: u32 = match mib {
        65536.. => 250,
        32768..=65535 => 210,
        16384..=32767 => 170,
        8192..=16383 => 130,
        4096..=8191 => 95,
        2048..=4095 => 60,
        1024..=2047 => 35,
        _ => {
            notes.push("memory under 1 GiB".to_string());
            15
        }
    };

    let whole_disks: Vec<_> = info.storage.iter().filter(|d| !d.is_partition).collect();
    let has_nvme = whole_disks.iter().any(|d| d.transport == "nvme");
    let has_ssd = whole_disks.iter().any(|d| !d.rotational);
    let has_trim = whole_disks.iter().any(|d| d.trim_supported);
    let total_disk_bytes: u64 = whole_disks.iter().map(|d| d.size_bytes).fold(0u64, u64::saturating_add);
    let mut storage_pts: u32 = if has_nvme {
        notes.push("NVMe storage detected".to_string());
        120
    } else if has_ssd {
        80
    } else if !whole_disks.is_empty() {
        notes.push("rotational disk storage only".to_string());
        30
    } else {
        0
    };
    if total_disk_bytes >= 1024 * 1024 * 1024 * 1024 {
        storage_pts += 60;
    } else if total_disk_bytes >= 200 * 1024 * 1024 * 1024 {
        storage_pts += 40;
    } else if total_disk_bytes >= 50 * 1024 * 1024 * 1024 {
        storage_pts += 20;
    }
    if has_trim {
        storage_pts += 20;
    }
    storage_pts = storage_pts.min(200);

    let virt_pts: u32 = match info.cpu.virtualization.as_str() {
        "none" => {
            notes.push("bare-metal host".to_string());
            150
        }
        "docker" | "podman" | "incus" | "lxc" | "container" => {
            notes.push(format!("container runtime ({})", info.cpu.virtualization));
            30
        }
        _ if info.cpu.kvm_available => {
            notes.push("nested KVM available".to_string());
            100
        }
        _ => 60,
    };

    let mut net_pts: u32 = if info.network.ipv4_capable && info.network.ipv6_capable {
        notes.push(format!("dual-stack IPv4 and IPv6 ({})", info.network.ipv6_mode));
        50
    } else if info.network.ipv4_capable || info.network.ipv6_capable {
        25
    } else {
        0
    };
    let max_speed = info.network.interfaces.iter().filter_map(|i| i.link_speed_mbps).max().unwrap_or(0);
    if max_speed >= 10_000 {
        net_pts += 50;
    } else if max_speed >= 1_000 {
        net_pts += 30;
    } else if max_speed > 0 {
        net_pts += 15;
    }
    net_pts = net_pts.min(100);

    let score = (cpu_pts + mem_pts + storage_pts + virt_pts + net_pts).min(1000);
    let class = match score {
        850..=1000 => "T5-dedicated",
        650..=849 => "T4-performance",
        400..=649 => "T3-standard",
        200..=399 => "T2-small",
        _ => "T1-micro",
    };
    HostTierScore { score, class: class.to_string(), notes }
}
