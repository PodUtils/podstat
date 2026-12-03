// SPDX-License-Identifier: 0BSD
//! Raw Linux `AF_NETLINK` `NETLINK_ROUTE` queries and alignment-safe parsers.

#[path = "netlink_sock.rs"]
mod sock;

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const AF_INET_LINUX: u8 = 2;
pub const AF_INET6_LINUX: u8 = 10;

pub const RTM_NEWLINK: u16 = 16;
pub const RTM_GETLINK: u16 = 18;
pub const RTM_NEWADDR: u16 = 20;
pub const RTM_GETADDR: u16 = 22;
pub const RTM_NEWROUTE: u16 = 24;
pub const RTM_GETROUTE: u16 = 26;

pub const IFF_UP: u32 = 0x1;
pub const IFF_RUNNING: u32 = 0x40;
pub const IFF_LOWER_UP: u32 = 0x10000;

pub const IFLA_IFNAME: u16 = 3;
pub const IFLA_MTU: u16 = 4;
pub const IFLA_OPERSTATE: u16 = 16;
pub const IFLA_STATS64: u16 = 23;

pub const IFA_ADDRESS: u16 = 1;
pub const IFA_LOCAL: u16 = 2;
pub const IFA_CACHEINFO: u16 = 6;
pub const IFA_FLAGS: u16 = 8;

pub const IFA_F_PERMANENT: u32 = 0x80;
pub const IFA_F_MANAGETEMPADDR: u32 = 0x100;
pub const IFA_F_STABLE_PRIVACY: u32 = 0x800;

pub const RT_SCOPE_UNIVERSE: u8 = 0;
pub const RTN_UNICAST: u8 = 1;
pub const RT_TABLE_MAIN: u32 = 254;
pub const RT_TABLE_LOCAL: u32 = 255;
pub const RTPROT_RA: u8 = 9;

pub const RTA_OIF: u16 = 4;
pub const RTA_GATEWAY: u16 = 5;
pub const RTA_PRIORITY: u16 = 6;
pub const RTA_MULTIPATH: u16 = 9;
pub const RTA_TABLE: u16 = 15;

/// Link metadata and 64-bit interface counters from `RTM_GETLINK`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetlinkLink {
    pub ifindex: u32,
    pub name: String,
    pub flags: u32,
    pub mtu: u32,
    pub oper_state: u8,
    pub oper_up: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

/// Interface address metadata from `RTM_GETADDR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlinkAddr {
    pub ifindex: u32,
    pub family: u8,
    pub prefix_len: u8,
    pub scope: u8,
    pub flags: u32,
    pub addr: IpAddr,
    pub valid_lft: Option<u32>,
    pub preferred_lft: Option<u32>,
    pub ipv6_config: Option<String>,
}

/// Parsed unicast default route from `RTM_GETROUTE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRoute {
    pub family: u8,
    pub table: u32,
    pub protocol: u8,
    pub priority: u32,
    pub oif: Option<u32>,
    pub gateway: Option<IpAddr>,
}

pub(crate) fn align4(n: usize) -> usize {
    (n + 3) & !3
}

pub(crate) fn read_u16_ne(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_ne_bytes(bytes))
}

pub(crate) fn read_u32_ne(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_ne_bytes(bytes))
}

pub(crate) fn read_i32_ne(buf: &[u8], off: usize) -> Option<i32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(i32::from_ne_bytes(bytes))
}

fn read_u64_ne(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_ne_bytes(bytes))
}

fn parse_rtattrs(mut buf: &[u8]) -> Vec<(u16, &[u8])> {
    let mut attrs = Vec::new();
    while buf.len() >= 4 {
        let Some(rta_len) = read_u16_ne(buf, 0).map(usize::from) else {
            break;
        };
        let Some(raw_type) = read_u16_ne(buf, 2) else {
            break;
        };
        if rta_len < 4 || rta_len > buf.len() {
            break;
        }
        let rta_type = raw_type & 0x3fff;
        attrs.push((rta_type, &buf[4..rta_len]));
        let step = align4(rta_len);
        if step > buf.len() {
            break;
        }
        buf = &buf[step..];
    }
    attrs
}

fn parse_ip_attr(family: u8, data: &[u8]) -> Option<IpAddr> {
    match (family, data.len()) {
        (AF_INET_LINUX, 4) => {
            let octets: [u8; 4] = data.try_into().ok()?;
            Some(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        (AF_INET6_LINUX, 16) => {
            let octets: [u8; 16] = data.try_into().ok()?;
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

/// Convert Linux `IF_OPER_*` byte value to a lowercase state label.
pub fn oper_state_name(oper_state: u8) -> &'static str {
    match oper_state {
        1 => "notpresent",
        2 => "down",
        3 => "lowerlayerdown",
        4 => "testing",
        5 => "dormant",
        6 => "up",
        _ => "unknown",
    }
}

/// Classify a global IPv6 address as `"ra"` or `"static"` from 32-bit `IFA_FLAGS` and lifetime.
pub fn classify_ipv6_addr_config(flags: u32, valid_lft: Option<u32>) -> &'static str {
    if (flags & IFA_F_PERMANENT) == 0 {
        return "ra";
    }
    let has_ra_privacy = (flags & (IFA_F_MANAGETEMPADDR | IFA_F_STABLE_PRIVACY)) != 0;
    if has_ra_privacy && valid_lft.is_some_and(|v| v != u32::MAX) {
        return "ra";
    }
    "static"
}

/// Parse one `RTM_NEWLINK` payload (`ifinfomsg` + `rtattr`s) safely without unaligned casts.
pub fn parse_rtm_newlink(payload: &[u8]) -> Option<NetlinkLink> {
    if payload.len() < 16 {
        return None;
    }
    let ifindex = u32::try_from(read_i32_ne(payload, 4)?).ok()?;
    let flags = read_u32_ne(payload, 8)?;
    let mut link = NetlinkLink { ifindex, flags, ..NetlinkLink::default() };

    for (rta_type, data) in parse_rtattrs(&payload[16..]) {
        match rta_type {
            IFLA_IFNAME => {
                let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                link.name = String::from_utf8_lossy(&data[..end]).into_owned();
            }
            IFLA_MTU => {
                if let Some(mtu) = read_u32_ne(data, 0) {
                    link.mtu = mtu;
                }
            }
            IFLA_OPERSTATE => {
                if let Some(&state) = data.first() {
                    link.oper_state = state;
                }
            }
            // `rtnl_link_stats64` has 23 to 25 u64 fields (184 to 200 bytes).
            IFLA_STATS64 if data.len() >= 184 => {
                link.rx_packets = read_u64_ne(data, 0).unwrap_or(0);
                link.tx_packets = read_u64_ne(data, 8).unwrap_or(0);
                link.rx_bytes = read_u64_ne(data, 16).unwrap_or(0);
                link.tx_bytes = read_u64_ne(data, 24).unwrap_or(0);
                link.rx_errors = read_u64_ne(data, 32).unwrap_or(0);
                link.tx_errors = read_u64_ne(data, 40).unwrap_or(0);
                link.rx_drops = read_u64_ne(data, 48).unwrap_or(0);
                link.tx_drops = read_u64_ne(data, 56).unwrap_or(0);
            }
            _ => {}
        }
    }
    if link.name.is_empty() {
        return None;
    }
    link.oper_up = link.oper_state == 6
        || (link.oper_state == 0 && (flags & IFF_UP) != 0 && (flags & (IFF_RUNNING | IFF_LOWER_UP)) != 0);
    Some(link)
}

/// Parse one `RTM_NEWADDR` payload (`ifaddrmsg` + `rtattr`s) safely without unaligned casts.
pub fn parse_rtm_newaddr(payload: &[u8]) -> Option<NetlinkAddr> {
    if payload.len() < 8 {
        return None;
    }
    let family = payload[0];
    let prefix_len = payload[1];
    let mut flags = u32::from(payload[2]);
    let scope = payload[3];
    let ifindex = read_u32_ne(payload, 4)?;

    let mut addr_attr = None;
    let mut local_attr = None;
    let mut preferred_lft = None;
    let mut valid_lft = None;

    for (rta_type, data) in parse_rtattrs(&payload[8..]) {
        match rta_type {
            IFA_FLAGS => {
                if let Some(f32) = read_u32_ne(data, 0) {
                    flags = f32;
                }
            }
            IFA_ADDRESS => addr_attr = parse_ip_attr(family, data),
            IFA_LOCAL => local_attr = parse_ip_attr(family, data),
            IFA_CACHEINFO if data.len() >= 16 => {
                preferred_lft = read_u32_ne(data, 0);
                valid_lft = read_u32_ne(data, 4);
            }
            _ => {}
        }
    }

    let addr = if family == AF_INET_LINUX { local_attr.or(addr_attr)? } else { addr_attr.or(local_attr)? };
    let ipv6_config = match addr {
        IpAddr::V6(v6)
            if scope == RT_SCOPE_UNIVERSE
                && !v6.is_loopback()
                && !v6.is_unspecified()
                && (v6.segments()[0] & 0xffc0) != 0xfe80 =>
        {
            Some(classify_ipv6_addr_config(flags, valid_lft).to_string())
        }
        _ => None,
    };

    Some(NetlinkAddr { ifindex, family, prefix_len, scope, flags, addr, valid_lft, preferred_lft, ipv6_config })
}

fn parse_multipath_first(family: u8, mut data: &[u8]) -> (Option<u32>, Option<IpAddr>) {
    while data.len() >= 8 {
        let Some(rtnh_len) = read_u16_ne(data, 0).map(usize::from) else {
            break;
        };
        let Some(ifidx_i32) = read_i32_ne(data, 4) else {
            break;
        };
        if rtnh_len < 8 || rtnh_len > data.len() {
            break;
        }
        let oif = u32::try_from(ifidx_i32).ok().filter(|&v| v > 0);
        let mut gw = None;
        for (rta_type, nested) in parse_rtattrs(&data[8..rtnh_len]) {
            if rta_type == RTA_GATEWAY {
                gw = parse_ip_attr(family, nested);
            }
        }
        if oif.is_some() || gw.is_some() {
            return (oif, gw);
        }
        let step = align4(rtnh_len);
        if step > data.len() {
            break;
        }
        data = &data[step..];
    }
    (None, None)
}

/// Parse one `RTM_NEWROUTE` payload into a unicast default route if `rtm_dst_len == 0`.
pub fn parse_rtm_newroute(payload: &[u8]) -> Option<ParsedRoute> {
    if payload.len() < 12 {
        return None;
    }
    let family = payload[0];
    let dst_len = payload[1];
    let mut table = u32::from(payload[4]);
    let protocol = payload[5];
    let rtm_type = payload[7];

    if dst_len != 0 || rtm_type != RTN_UNICAST || (family != AF_INET_LINUX && family != AF_INET6_LINUX) {
        return None;
    }

    let mut oif = None;
    let mut gateway = None;
    let mut priority = 0u32;

    for (rta_type, data) in parse_rtattrs(&payload[12..]) {
        match rta_type {
            RTA_TABLE => {
                if let Some(t) = read_u32_ne(data, 0) {
                    table = t;
                }
            }
            RTA_OIF => oif = read_u32_ne(data, 0).filter(|&v| v > 0),
            RTA_GATEWAY => gateway = parse_ip_attr(family, data),
            RTA_PRIORITY => {
                if let Some(p) = read_u32_ne(data, 0) {
                    priority = p;
                }
            }
            RTA_MULTIPATH => {
                let (mp_oif, mp_gw) = parse_multipath_first(family, data);
                if oif.is_none() {
                    oif = mp_oif;
                }
                if gateway.is_none() {
                    gateway = mp_gw;
                }
            }
            _ => {}
        }
    }

    if table == RT_TABLE_LOCAL || (oif.is_none() && gateway.is_none()) {
        return None;
    }
    Some(ParsedRoute { family, table, protocol, priority, oif, gateway })
}

fn format_route(route: &ParsedRoute, ifnames: &BTreeMap<u32, String>) -> String {
    let iface = route.oif.map(|idx| ifnames.get(&idx).cloned().unwrap_or_else(|| format!("if{idx}")));
    match (iface, route.gateway) {
        (Some(dev), Some(gw)) => format!("{dev} via {gw}"),
        (Some(dev), None) => dev,
        (None, Some(gw)) => format!("via {gw}"),
        (None, None) => String::new(),
    }
}

/// Choose preferred IPv4 and IPv6 default routes (`RT_TABLE_MAIN` first, lowest metric).
pub fn select_default_routes(
    routes: &[ParsedRoute],
    ifnames: &BTreeMap<u32, String>,
) -> (Option<String>, Option<String>, Option<u8>) {
    let pick = |fam: u8| -> Option<&ParsedRoute> {
        let mut candidates: Vec<&ParsedRoute> = routes.iter().filter(|r| r.family == fam).collect();
        candidates.sort_by_key(|r| (u8::from(r.table != RT_TABLE_MAIN), r.priority));
        candidates.into_iter().next()
    };
    let v4 = pick(AF_INET_LINUX).map(|r| format_route(r, ifnames));
    let v6_route = pick(AF_INET6_LINUX);
    let v6 = v6_route.map(|r| format_route(r, ifnames));
    let v6_proto = v6_route.map(|r| r.protocol);
    (v4, v6, v6_proto)
}

/// Query all network links and 64-bit counters via `RTM_GETLINK`.
pub fn query_links() -> io::Result<Vec<NetlinkLink>> {
    let msgs = sock::netlink_dump(RTM_GETLINK, &[0u8; 16])?;
    Ok(msgs.into_iter().filter(|(t, _)| *t == RTM_NEWLINK).filter_map(|(_, body)| parse_rtm_newlink(&body)).collect())
}

/// Query all interface addresses via `RTM_GETADDR`.
pub fn query_addrs() -> io::Result<Vec<NetlinkAddr>> {
    let msgs = sock::netlink_dump(RTM_GETADDR, &[0u8; 8])?;
    Ok(msgs.into_iter().filter(|(t, _)| *t == RTM_NEWADDR).filter_map(|(_, body)| parse_rtm_newaddr(&body)).collect())
}

/// Query default IPv4 and IPv6 routes plus IPv6 route protocol (`RTPROT_RA = 9`) via `RTM_GETROUTE`.
pub fn query_default_routes() -> io::Result<(Option<String>, Option<String>, Option<u8>)> {
    let msgs = sock::netlink_dump(RTM_GETROUTE, &[0u8; 12])?;
    let ifnames: BTreeMap<u32, String> =
        query_links().unwrap_or_default().into_iter().map(|l| (l.ifindex, l.name)).collect();
    let routes: Vec<ParsedRoute> = msgs
        .into_iter()
        .filter(|(t, _)| *t == RTM_NEWROUTE)
        .filter_map(|(_, body)| parse_rtm_newroute(&body))
        .collect();
    Ok(select_default_routes(&routes, &ifnames))
}

#[cfg(test)]
#[path = "netlink_tests.rs"]
mod tests;
