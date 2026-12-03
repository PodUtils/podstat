// SPDX-License-Identifier: 0BSD
//! Structured hardware, storage, network, and runtime inventory schema (`podstat.info.v1`).

use crate::telemetry::MountSample;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// CPU cache level description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheInfo {
    pub level: u8,
    pub kind: String,
    pub size_kb: u64,
}

/// Structured CPU inventory including virtualization and mitigations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuInfo {
    pub vendor: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stepping: Option<u32>,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub caches: Vec<CacheInfo>,
    pub virtualization: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hypervisor_vendor: Option<String>,
    pub kvm_available: bool,
    pub mitigations: BTreeMap<String, String>,
}

/// Memory, swap, and zswap inventory summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemInfoSummary {
    pub total_mib: u64,
    pub swap_mib: u64,
    pub zswap_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zswap_compressor: Option<String>,
}

/// Attached block device inventory (includes unmounted raw disks).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub size_bytes: u64,
    pub transport: String,
    pub rotational: bool,
    pub trim_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub mounted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mountpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    pub is_partition: bool,
}

/// Interface address and link metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetInterfaceInfo {
    pub ifindex: u32,
    pub name: String,
    pub oper_state: String,
    pub mtu: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_speed_mbps: Option<u64>,
    pub ipv4_addrs: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub ipv6_config: String,
}

/// Host network capability summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkHostInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_route_v4: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_route_v6: Option<String>,
    pub ipv4_capable: bool,
    pub ipv6_capable: bool,
    pub ipv6_mode: String,
    pub interfaces: Vec<NetInterfaceInfo>,
}

/// Detected container and VM runtimes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInventory {
    pub docker: bool,
    pub podman: bool,
    pub incus: bool,
    pub podvm: bool,
    pub systemd: bool,
}

/// Deterministic hardware capability score and tier label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostTierScore {
    pub score: u32,
    pub class: String,
    pub notes: Vec<String>,
}

/// Complete read-only structured hostinfo document (`podstat.info.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfoV1 {
    pub schema: String,
    pub collected_at_s: i64,
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub uptime_s: f64,
    pub cpu: CpuInfo,
    pub memory: MemInfoSummary,
    pub storage: Vec<BlockDeviceInfo>,
    pub mounts: Vec<MountSample>,
    pub network: NetworkHostInfo,
    pub runtimes: RuntimeInventory,
    pub tier: HostTierScore,
}
