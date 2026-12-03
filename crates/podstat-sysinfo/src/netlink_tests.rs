// SPDX-License-Identifier: 0BSD
//! Unit tests for raw Netlink message parsers and IPv6 RA vs static classification.

use super::*;

fn push_attr(buf: &mut Vec<u8>, rta_type: u16, payload: &[u8]) {
    let rta_len = (4 + payload.len()) as u16;
    buf.extend_from_slice(&rta_len.to_ne_bytes());
    buf.extend_from_slice(&rta_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    let pad = align4(buf.len()) - buf.len();
    buf.resize(buf.len() + pad, 0);
}

#[test]
fn parse_rtm_newlink_with_stats64() {
    let mut payload = Vec::new();
    // ifinfomsg: family=0, pad=0, type=1, ifindex=2, flags=IFF_UP|IFF_RUNNING, change=0
    payload.push(0);
    payload.push(0);
    payload.extend_from_slice(&1u16.to_ne_bytes());
    payload.extend_from_slice(&2i32.to_ne_bytes());
    payload.extend_from_slice(&(IFF_UP | IFF_RUNNING).to_ne_bytes());
    payload.extend_from_slice(&0u32.to_ne_bytes());

    push_attr(&mut payload, IFLA_IFNAME, b"eth0\0");
    push_attr(&mut payload, IFLA_MTU, &1500u32.to_ne_bytes());
    push_attr(&mut payload, IFLA_OPERSTATE, &[6u8]);

    let mut stats = Vec::with_capacity(200);
    let fields: [u64; 25] = [100, 200, 10_000, 20_000, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    for val in fields {
        stats.extend_from_slice(&val.to_ne_bytes());
    }
    push_attr(&mut payload, IFLA_STATS64, &stats);

    let link = parse_rtm_newlink(&payload).expect("parse link");
    assert_eq!(link.ifindex, 2);
    assert_eq!(link.name, "eth0");
    assert_eq!(link.mtu, 1500);
    assert!(link.oper_up);
    assert_eq!(link.rx_packets, 100);
    assert_eq!(link.tx_packets, 200);
    assert_eq!(link.rx_bytes, 10_000);
    assert_eq!(link.tx_bytes, 20_000);
    assert_eq!(link.rx_errors, 1);
    assert_eq!(link.tx_errors, 2);
    assert_eq!(link.rx_drops, 3);
    assert_eq!(link.tx_drops, 4);
}

#[test]
fn parse_rtm_newaddr_ipv6_ra_vs_static() {
    let v6_global: Ipv6Addr = "2001:db8::42".parse().expect("v6");

    // Non-permanent address -> RA
    let mut ra_msg = vec![AF_INET6_LINUX, 64, 0, RT_SCOPE_UNIVERSE];
    ra_msg.extend_from_slice(&2u32.to_ne_bytes());
    push_attr(&mut ra_msg, IFA_ADDRESS, &v6_global.octets());
    push_attr(&mut ra_msg, IFA_FLAGS, &0u32.to_ne_bytes());
    let mut cache = Vec::new();
    cache.extend_from_slice(&3600u32.to_ne_bytes());
    cache.extend_from_slice(&7200u32.to_ne_bytes());
    cache.extend_from_slice(&0u32.to_ne_bytes());
    cache.extend_from_slice(&0u32.to_ne_bytes());
    push_attr(&mut ra_msg, IFA_CACHEINFO, &cache);
    let parsed_ra = parse_rtm_newaddr(&ra_msg).expect("parse ra addr");
    assert_eq!(parsed_ra.ipv6_config.as_deref(), Some("ra"));

    // Permanent + STABLE_PRIVACY + finite valid lifetime -> RA
    let mut priv_msg = vec![AF_INET6_LINUX, 64, 0x80, RT_SCOPE_UNIVERSE];
    priv_msg.extend_from_slice(&2u32.to_ne_bytes());
    push_attr(&mut priv_msg, IFA_ADDRESS, &v6_global.octets());
    push_attr(&mut priv_msg, IFA_FLAGS, &(IFA_F_PERMANENT | IFA_F_STABLE_PRIVACY).to_ne_bytes());
    push_attr(&mut priv_msg, IFA_CACHEINFO, &cache);
    let parsed_priv = parse_rtm_newaddr(&priv_msg).expect("parse priv ra addr");
    assert_eq!(parsed_priv.ipv6_config.as_deref(), Some("ra"));

    // Permanent + infinite lifetime -> static
    let mut static_msg = vec![AF_INET6_LINUX, 64, 0x80, RT_SCOPE_UNIVERSE];
    static_msg.extend_from_slice(&2u32.to_ne_bytes());
    push_attr(&mut static_msg, IFA_ADDRESS, &v6_global.octets());
    push_attr(&mut static_msg, IFA_FLAGS, &IFA_F_PERMANENT.to_ne_bytes());
    let mut inf_cache = Vec::new();
    inf_cache.extend_from_slice(&u32::MAX.to_ne_bytes());
    inf_cache.extend_from_slice(&u32::MAX.to_ne_bytes());
    inf_cache.extend_from_slice(&0u32.to_ne_bytes());
    inf_cache.extend_from_slice(&0u32.to_ne_bytes());
    push_attr(&mut static_msg, IFA_CACHEINFO, &inf_cache);
    let parsed_static = parse_rtm_newaddr(&static_msg).expect("parse static addr");
    assert_eq!(parsed_static.ipv6_config.as_deref(), Some("static"));
}

#[test]
fn parse_rtm_newroute_multipath_and_ra_protocol() {
    let gw6: Ipv6Addr = "fe80::1".parse().expect("gw6");
    let mut rt = vec![AF_INET6_LINUX, 0, 0, 0, 0, RTPROT_RA, 0, RTN_UNICAST];
    rt.extend_from_slice(&0u32.to_ne_bytes());
    push_attr(&mut rt, RTA_TABLE, &RT_TABLE_MAIN.to_ne_bytes());
    push_attr(&mut rt, RTA_PRIORITY, &1024u32.to_ne_bytes());

    let mut nh = Vec::new();
    let mut nested = Vec::new();
    push_attr(&mut nested, RTA_GATEWAY, &gw6.octets());
    let nh_len = (8 + nested.len()) as u16;
    nh.extend_from_slice(&nh_len.to_ne_bytes());
    nh.push(0);
    nh.push(0);
    nh.extend_from_slice(&2i32.to_ne_bytes());
    nh.extend_from_slice(&nested);
    push_attr(&mut rt, RTA_MULTIPATH, &nh);

    let parsed = parse_rtm_newroute(&rt).expect("parse v6 multipath route");
    assert_eq!(parsed.protocol, RTPROT_RA);
    assert_eq!(parsed.oif, Some(2));
    assert_eq!(parsed.gateway, Some(IpAddr::V6(gw6)));

    let mut ifnames = BTreeMap::new();
    ifnames.insert(2, "eth0".to_string());
    let (v4, v6, proto) = select_default_routes(&[parsed], &ifnames);
    assert!(v4.is_none());
    assert_eq!(v6.as_deref(), Some("eth0 via fe80::1"));
    assert_eq!(proto, Some(RTPROT_RA));
}
