// SPDX-License-Identifier: 0BSD
//! Unit tests for network counter, route, IPv6 RA/static, and glob filter parsers.

use super::*;

#[test]
fn proc_net_dev_and_rate_deltas() {
    let prev_txt = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0
  eth0: 50000 500 1 2 0 0 0 0 80000 600 3 4 0 0 0 0
";
    let curr_txt = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0
  eth0: 70000 700 1 2 0 0 0 0 120000 1000 3 5 0 0 0 0
";
    let prev = parse_proc_net_dev(prev_txt);
    let curr = parse_proc_net_dev(curr_txt);
    assert_eq!(curr.len(), 2);
    let sample = compute_net_sample(Some(&prev[1]), &curr[1], 2.0);
    assert_eq!(sample.name, "eth0");
    assert!((sample.rx_bps - 10_000.0).abs() < 1e-6);
    assert!((sample.tx_bps - 20_000.0).abs() < 1e-6);
    assert!((sample.rx_pps - 100.0).abs() < 1e-6);
    assert!((sample.tx_pps - 200.0).abs() < 1e-6);
    assert_eq!(sample.tx_drops, 5);
}

#[test]
fn proc_net_route_ipv4_little_endian() {
    let fixture = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
eth1\t00000000\t0100000A\t0003\t0\t0\t200\t00000000\t0\t0\t0
";
    assert_eq!(parse_proc_net_route(fixture).as_deref(), Some("eth0 via 192.168.1.1"));
}

#[test]
fn proc_net_ipv6_route_ra_and_static() {
    let ra_fixture = "\
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00050003 ens3
";
    assert_eq!(parse_proc_net_ipv6_route(ra_fixture), Some(("ens3 via fe80::1".to_string(), true)));

    let static_fixture = "\
00000000000000000000000000000000 00 00000000000000000000000000000000 00 20010db8000000000000000000000001 00000064 00000001 00000000 00000003 eth0
";
    assert_eq!(parse_proc_net_ipv6_route(static_fixture), Some(("eth0 via 2001:db8::1".to_string(), false)));
}

#[test]
fn interface_filter_globs_and_defaults() {
    assert!(!should_include_iface("lo", &[], &[]));
    assert!(!should_include_iface("veth0", &[], &[]));
    assert!(!should_include_iface("veth9a1b2c", &[], &[]));
    assert!(should_include_iface("eth0", &[], &[]));
    assert!(should_include_iface("tailscale0", &[], &[]));
    assert!(should_include_iface("wg0", &[], &[]));
    assert!(should_include_iface("br-incus0", &[], &[]));

    let veth_inc = vec!["veth*".to_string()];
    assert!(should_include_iface("veth9a1b2c", &veth_inc, &[]));
    assert!(!should_include_iface("veth9a1b2c", &veth_inc, &["veth9*".to_string()]));

    let inc = vec!["eth*".to_string(), "tailscale?".to_string()];
    let exc = vec!["eth1".to_string()];
    assert!(should_include_iface("eth0", &inc, &exc));
    assert!(!should_include_iface("eth1", &inc, &exc));
    assert!(should_include_iface("tailscale0", &inc, &exc));
    assert!(!should_include_iface("docker0", &inc, &exc));
    assert_eq!(parse_link_speed_mbps("-1\n"), None);
    assert_eq!(parse_link_speed_mbps("10000\n"), Some(10_000));
}
