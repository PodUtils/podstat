// SPDX-License-Identifier: 0BSD
//! Unit tests for hostinfo parsers, virtualization detection, and deterministic tier scoring.

use super::*;
use podstat_schema::hostinfo::{BlockDeviceInfo, NetInterfaceInfo, NetworkHostInfo};

#[test]
fn parse_os_release_and_cache_sizes() {
    let os_txt = "\
NAME=\"Debian GNU/Linux\"
VERSION_ID=\"13\"
PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"
";
    assert_eq!(parse_os_release(os_txt).as_deref(), Some("Debian GNU/Linux 13 (trixie)"));
    assert_eq!(parse_os_release("NAME=Alpine\nVERSION_ID=3.21\n").as_deref(), Some("Alpine 3.21"));
    assert_eq!(parse_cache_size_kb("32K"), Some(32));
    assert_eq!(parse_cache_size_kb("16M"), Some(16 * 1024));
    assert_eq!(parse_cache_size_kb("1G"), Some(1024 * 1024));
}

#[test]
fn parse_proc_cpuinfo_x86_and_arm() {
    let x86 = "\
processor\t: 0
vendor_id\t: AuthenticAMD
cpu family\t: 25
model\t\t: 1
model name\t: AMD EPYC 7763 64-Core Processor
stepping\t: 1
physical id\t: 0
core id\t\t: 0
flags\t\t: fpu vme hypervisor

processor\t: 1
vendor_id\t: AuthenticAMD
cpu family\t: 25
model\t\t: 1
model name\t: AMD EPYC 7763 64-Core Processor
stepping\t: 1
physical id\t: 0
core id\t\t: 0
flags\t\t: fpu vme hypervisor

processor\t: 2
vendor_id\t: AuthenticAMD
cpu family\t: 25
model\t\t: 1
model name\t: AMD EPYC 7763 64-Core Processor
stepping\t: 1
physical id\t: 0
core id\t\t: 1
flags\t\t: fpu vme hypervisor
";
    let parsed = parse_proc_cpuinfo(x86);
    assert_eq!(parsed.vendor, "AuthenticAMD");
    assert_eq!(parsed.family, Some(25));
    assert_eq!(parsed.logical_cores, 3);
    assert_eq!(parsed.physical_cores, 2);
    assert!(parsed.has_hypervisor_flag);

    let arm = "\
processor\t: 0
CPU implementer\t: 0xc0
CPU part\t: 0xac3
Features\t: fp asimd
";
    let parsed_arm = parse_proc_cpuinfo(arm);
    assert_eq!(parsed_arm.vendor, "Ampere");
    assert_eq!(parsed_arm.model, "ARM part 0xac3");
    assert_eq!(parsed_arm.logical_cores, 1);
}

#[test]
fn virtualization_detection_matrix() {
    assert_eq!(
        detect_virtualization(false, &[], None, true, false),
        ("docker".to_string(), Some("Docker".to_string()))
    );
    assert_eq!(
        detect_virtualization(false, &[], Some("0::/incus.payload"), false, false),
        ("incus".to_string(), Some("Incus".to_string()))
    );
    assert_eq!(
        detect_virtualization(true, &["QEMU", "Standard PC"], None, false, false),
        ("qemu".to_string(), Some("QEMU".to_string()))
    );
    assert_eq!(detect_virtualization(false, &["Supermicro", "X12DPi"], None, false, false), ("none".to_string(), None));
}

#[test]
fn deterministic_host_tier_scoring() {
    let micro = HostInfoV1 {
        schema: SCHEMA_INFO_V1.into(),
        collected_at_s: 1_700_000_000,
        hostname: "micro".into(),
        os: "Debian 13".into(),
        kernel: "6.12".into(),
        arch: "x86_64".into(),
        uptime_s: 100.0,
        cpu: CpuInfo { physical_cores: 1, logical_cores: 1, virtualization: "docker".into(), ..CpuInfo::default() },
        memory: MemInfoSummary { total_mib: 512, ..MemInfoSummary::default() },
        storage: Vec::new(),
        mounts: Vec::new(),
        network: NetworkHostInfo { ipv4_capable: true, ..NetworkHostInfo::default() },
        runtimes: RuntimeInventory::default(),
        tier: HostTierScore::default(),
    };
    let micro_tier = compute_host_tier(&micro);
    assert_eq!(micro_tier.class, "T1-micro");
    assert!(micro_tier.score < 200);

    let dedicated = HostInfoV1 {
        schema: SCHEMA_INFO_V1.into(),
        collected_at_s: 1_700_000_000,
        hostname: "metal".into(),
        os: "Debian 13".into(),
        kernel: "6.12".into(),
        arch: "x86_64".into(),
        uptime_s: 10_000.0,
        cpu: CpuInfo {
            physical_cores: 32,
            logical_cores: 64,
            virtualization: "none".into(),
            kvm_available: true,
            ..CpuInfo::default()
        },
        memory: MemInfoSummary { total_mib: 131_072, ..MemInfoSummary::default() },
        storage: vec![BlockDeviceInfo {
            name: "nvme0n1".into(),
            size_bytes: 2 * 1024 * 1024 * 1024 * 1024,
            transport: "nvme".into(),
            rotational: false,
            trim_supported: true,
            is_partition: false,
            ..BlockDeviceInfo::default()
        }],
        mounts: Vec::new(),
        network: NetworkHostInfo {
            ipv4_capable: true,
            ipv6_capable: true,
            ipv6_mode: "static".into(),
            interfaces: vec![NetInterfaceInfo {
                name: "eth0".into(),
                link_speed_mbps: Some(10_000),
                ..NetInterfaceInfo::default()
            }],
            ..NetworkHostInfo::default()
        },
        runtimes: RuntimeInventory::default(),
        tier: HostTierScore::default(),
    };
    let ded_tier = compute_host_tier(&dedicated);
    assert_eq!(ded_tier.class, "T5-dedicated");
    assert_eq!(ded_tier.score, 1000);
}
