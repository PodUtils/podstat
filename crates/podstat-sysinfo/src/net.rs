// SPDX-License-Identifier: 0BSD
//! Network interface counter, route, IPv6 mode, and interface filtering collectors.

use crate::netlink::{self, AF_INET_LINUX, AF_INET6_LINUX, RTPROT_RA};
use podstat_schema::hostinfo::{NetInterfaceInfo, NetworkHostInfo};
use podstat_schema::telemetry::NetInterfaceSample;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Raw per-interface counters and link attributes from Netlink or `/proc/net/dev`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawNetDev {
    pub ifindex: u32,
    pub name: String,
    pub oper_up: bool,
    pub oper_state: String,
    pub link_speed_mbps: Option<u64>,
    pub mtu: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

/// Parse `/sys/class/net/<iface>/speed` text (`-1` or `0` means unknown).
pub fn parse_link_speed_mbps(text: &str) -> Option<u64> {
    let val = text.trim().parse::<i64>().ok()?;
    if val <= 0 || val == i64::from(u32::MAX) {
        return None;
    }
    u64::try_from(val).ok()
}

/// Parse `/proc/net/dev` counters for all interfaces.
pub fn parse_proc_net_dev(text: &str) -> Vec<RawNetDev> {
    let mut out = Vec::new();
    for line in text.lines().skip(2) {
        let Some((raw_name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        let cols: Vec<u64> = rest.split_whitespace().filter_map(|t| t.parse::<u64>().ok()).collect();
        if cols.len() < 16 {
            continue;
        }
        out.push(RawNetDev {
            name: name.to_string(),
            rx_bytes: cols[0],
            rx_packets: cols[1],
            rx_errors: cols[2],
            rx_drops: cols[3],
            tx_bytes: cols[8],
            tx_packets: cols[9],
            tx_errors: cols[10],
            tx_drops: cols[11],
            oper_state: "unknown".to_string(),
            ..RawNetDev::default()
        });
    }
    out
}

/// Parse `/proc/net/route` (little-endian hex) and return the lowest-metric IPv4 default route.
pub fn parse_proc_net_route(text: &str) -> Option<String> {
    let mut best: Option<(u32, String)> = None;
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 8 {
            continue;
        }
        let iface = cols[0];
        let dest = cols[1];
        let gw_hex = cols[2];
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        let metric = cols[6].parse::<u32>().unwrap_or(u32::MAX);
        let mask = cols[7];
        // RTF_UP = 0x1.
        if dest != "00000000" || mask != "00000000" || (flags & 0x1) == 0 {
            continue;
        }
        let Ok(gw_raw) = u32::from_str_radix(gw_hex, 16) else {
            continue;
        };
        let gw = Ipv4Addr::from(gw_raw.to_le_bytes());
        let formatted = if gw.is_unspecified() { iface.to_string() } else { format!("{iface} via {gw}") };
        if best.as_ref().is_none_or(|(m, _)| metric < *m) {
            best = Some((metric, formatted));
        }
    }
    best.map(|(_, s)| s)
}

/// Parse `/proc/net/ipv6_route` (big-endian hex) and return `(route_label, is_ra)`.
pub fn parse_proc_net_ipv6_route(text: &str) -> Option<(String, bool)> {
    const RTF_UP: u32 = 0x0001;
    const RTF_REJECT: u32 = 0x0200;
    const RTF_DEFAULT: u32 = 0x0001_0000;
    const RTF_ADDRCONF: u32 = 0x0004_0000;

    let mut best: Option<(u32, String, bool)> = None;
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dst = cols[0];
        let dst_len = cols[1];
        let next_hop_hex = cols[4];
        let metric = u32::from_str_radix(cols[5], 16).unwrap_or(u32::MAX);
        let flags = u32::from_str_radix(cols[8], 16).unwrap_or(0);
        let iface = cols[9];
        if dst != "00000000000000000000000000000000"
            || dst_len != "00"
            || (flags & RTF_UP) == 0
            || (flags & RTF_REJECT) != 0
            || iface == "lo"
        {
            continue;
        }
        let Ok(nh_val) = u128::from_str_radix(next_hop_hex, 16) else {
            continue;
        };
        let gw = Ipv6Addr::from(nh_val);
        let is_ra = (flags & (RTF_DEFAULT | RTF_ADDRCONF)) == (RTF_DEFAULT | RTF_ADDRCONF);
        let formatted = if gw.is_unspecified() { iface.to_string() } else { format!("{iface} via {gw}") };
        if best.as_ref().is_none_or(|(m, _, _)| metric < *m) {
            best = Some((metric, formatted, is_ra));
        }
    }
    best.map(|(_, s, ra)| (s, ra))
}

/// Match a simple glob pattern supporting `*` and `?` wildcards.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Decide whether an interface should be included in telemetry frames.
///
/// Excludes `lo` and ephemeral container `veth*` interfaces by default when
/// `include_globs` is empty. Keeps bridges, VLANs, `tailscale0`, WireGuard
/// (`wg*`), and physical NICs unless matched by `exclude_globs`.
pub fn should_include_iface(name: &str, include_globs: &[String], exclude_globs: &[String]) -> bool {
    if exclude_globs.iter().any(|pat| glob_match(pat, name)) {
        return false;
    }
    if !include_globs.is_empty() {
        return include_globs.iter().any(|pat| glob_match(pat, name));
    }
    name != "lo" && !name.starts_with("veth")
}

/// Compute per-interface rates (`rx_bps`, `tx_bps`, `rx_pps`, `tx_pps`) from two raw snapshots.
pub fn compute_net_sample(prev: Option<&RawNetDev>, curr: &RawNetDev, dt_s: f64) -> NetInterfaceSample {
    let (rx_bps, tx_bps, rx_pps, tx_pps) = match prev {
        Some(p) if dt_s > 0.0 => (
            (curr.rx_bytes.saturating_sub(p.rx_bytes) as f64) / dt_s,
            (curr.tx_bytes.saturating_sub(p.tx_bytes) as f64) / dt_s,
            (curr.rx_packets.saturating_sub(p.rx_packets) as f64) / dt_s,
            (curr.tx_packets.saturating_sub(p.tx_packets) as f64) / dt_s,
        ),
        _ => (0.0, 0.0, 0.0, 0.0),
    };
    NetInterfaceSample {
        ifindex: curr.ifindex,
        name: curr.name.clone(),
        oper_up: curr.oper_up,
        link_speed_mbps: curr.link_speed_mbps,
        mtu: curr.mtu,
        rx_bytes: curr.rx_bytes,
        tx_bytes: curr.tx_bytes,
        rx_packets: curr.rx_packets,
        tx_packets: curr.tx_packets,
        rx_drops: curr.rx_drops,
        tx_drops: curr.tx_drops,
        rx_errors: curr.rx_errors,
        tx_errors: curr.tx_errors,
        rx_bps,
        tx_bps,
        rx_pps,
        tx_pps,
    }
}

#[cfg(target_os = "linux")]
fn read_sys_speed(iface: &str) -> Option<u64> {
    let text = fs::read_to_string(format!("/sys/class/net/{iface}/speed")).ok()?;
    parse_link_speed_mbps(&text)
}

#[cfg(target_os = "linux")]
fn enrich_proc_net_dev(dev: &mut RawNetDev) {
    let base = format!("/sys/class/net/{}", dev.name);
    if let Ok(s) = fs::read_to_string(format!("{base}/ifindex"))
        && let Ok(idx) = s.trim().parse::<u32>()
    {
        dev.ifindex = idx;
    }
    if let Ok(s) = fs::read_to_string(format!("{base}/mtu"))
        && let Ok(mtu) = s.trim().parse::<u32>()
    {
        dev.mtu = mtu;
    }
    if let Ok(s) = fs::read_to_string(format!("{base}/operstate")) {
        let st = s.trim().to_ascii_lowercase();
        dev.oper_up = st == "up";
        dev.oper_state = st;
    }
    if !dev.oper_up
        && dev.oper_state == "unknown"
        && let Ok(c) = fs::read_to_string(format!("{base}/carrier"))
    {
        dev.oper_up = c.trim() == "1";
    }
    dev.link_speed_mbps = read_sys_speed(&dev.name);
}

/// Collect raw interface counters via Netlink `RTM_GETLINK`, falling back to `/proc/net/dev`.
#[cfg(target_os = "linux")]
pub fn collect_net_raw() -> io::Result<Vec<RawNetDev>> {
    if let Ok(links) = netlink::query_links()
        && !links.is_empty()
    {
        return Ok(links
            .into_iter()
            .map(|l| RawNetDev {
                ifindex: l.ifindex,
                oper_state: netlink::oper_state_name(l.oper_state).to_string(),
                link_speed_mbps: read_sys_speed(&l.name),
                name: l.name,
                oper_up: l.oper_up,
                mtu: l.mtu,
                rx_bytes: l.rx_bytes,
                tx_bytes: l.tx_bytes,
                rx_packets: l.rx_packets,
                tx_packets: l.tx_packets,
                rx_drops: l.rx_drops,
                tx_drops: l.tx_drops,
                rx_errors: l.rx_errors,
                tx_errors: l.tx_errors,
            })
            .collect());
    }
    let text = fs::read_to_string("/proc/net/dev")?;
    let mut devs = parse_proc_net_dev(&text);
    for dev in &mut devs {
        enrich_proc_net_dev(dev);
    }
    Ok(devs)
}

#[cfg(not(target_os = "linux"))]
pub fn collect_net_raw() -> io::Result<Vec<RawNetDev>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "network counters require linux"))
}

#[cfg(target_os = "linux")]
fn apply_proc_route_fallbacks(
    mut default_v4: Option<String>,
    mut default_v6: Option<String>,
    mut v6_is_ra: bool,
) -> (Option<String>, Option<String>, bool) {
    if default_v4.is_none()
        && let Ok(text) = fs::read_to_string("/proc/net/route")
    {
        default_v4 = parse_proc_net_route(&text);
    }
    if default_v6.is_none()
        && let Ok(text) = fs::read_to_string("/proc/net/ipv6_route")
        && let Some((rt, ra)) = parse_proc_net_ipv6_route(&text)
    {
        default_v6 = Some(rt);
        v6_is_ra = ra;
    }
    (default_v4, default_v6, v6_is_ra)
}

#[cfg(not(target_os = "linux"))]
fn apply_proc_route_fallbacks(
    default_v4: Option<String>,
    default_v6: Option<String>,
    v6_is_ra: bool,
) -> (Option<String>, Option<String>, bool) {
    (default_v4, default_v6, v6_is_ra)
}

/// Collect structured host network capability summary for `HostInfoV1`.
pub fn collect_network_host_info() -> NetworkHostInfo {
    let devs = collect_net_raw().unwrap_or_default();
    let addrs = netlink::query_addrs().unwrap_or_default();

    let mut v4_by_if: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut v6_by_if: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut v6_cfg_by_if: BTreeMap<u32, String> = BTreeMap::new();

    for addr in addrs {
        let cidr = format!("{}/{}", addr.addr, addr.prefix_len);
        match addr.family {
            AF_INET_LINUX => v4_by_if.entry(addr.ifindex).or_default().push(cidr),
            AF_INET6_LINUX => {
                v6_by_if.entry(addr.ifindex).or_default().push(cidr);
                if let Some(cfg) = addr.ipv6_config {
                    let entry = v6_cfg_by_if.entry(addr.ifindex).or_default();
                    if entry.is_empty() || cfg == "ra" {
                        *entry = cfg;
                    }
                }
            }
            _ => {}
        }
    }

    let (rt_v4, rt_v6, rt_v6_ra) = match netlink::query_default_routes() {
        Ok((v4, v6, proto)) => (v4, v6, proto == Some(RTPROT_RA)),
        Err(_) => (None, None, false),
    };
    let (default_v4, default_v6, v6_is_ra) = apply_proc_route_fallbacks(rt_v4, rt_v6, rt_v6_ra);

    let mut any_global_v4 = false;
    let mut any_global_v6 = false;
    let mut any_ra_addr = false;
    let mut any_static_addr = false;

    let mut interfaces = Vec::new();
    for dev in devs {
        if dev.name == "lo" {
            continue;
        }
        let ipv4_addrs = v4_by_if.remove(&dev.ifindex).unwrap_or_default();
        let ipv6_addrs = v6_by_if.remove(&dev.ifindex).unwrap_or_default();
        if !ipv4_addrs.is_empty() {
            any_global_v4 = true;
        }
        let ipv6_config = match v6_cfg_by_if.remove(&dev.ifindex) {
            Some(cfg) => {
                any_global_v6 = true;
                if cfg == "ra" {
                    any_ra_addr = true;
                } else {
                    any_static_addr = true;
                }
                cfg
            }
            None => "none".to_string(),
        };
        interfaces.push(NetInterfaceInfo {
            ifindex: dev.ifindex,
            name: dev.name,
            oper_state: dev.oper_state,
            mtu: dev.mtu,
            link_speed_mbps: dev.link_speed_mbps,
            ipv4_addrs,
            ipv6_addrs,
            ipv6_config,
        });
    }

    let ipv4_capable = default_v4.is_some() || any_global_v4;
    let ipv6_capable = default_v6.is_some() || any_global_v6;
    let ipv6_mode = if !ipv6_capable {
        "none"
    } else if v6_is_ra || any_ra_addr {
        "ra"
    } else if any_static_addr || default_v6.is_some() {
        "static"
    } else {
        "unknown"
    };

    NetworkHostInfo {
        default_route_v4: default_v4,
        default_route_v6: default_v6,
        ipv4_capable,
        ipv6_capable,
        ipv6_mode: ipv6_mode.to_string(),
        interfaces,
    }
}

#[cfg(test)]
#[path = "net_tests.rs"]
mod tests;
