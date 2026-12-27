//! Port of packages/api/src/tailnet-address.test.ts
use super::*;

fn on(address: &str) -> InterfaceAddress {
    InterfaceAddress { address: address.into(), family: None }
}

/// isTailnetAddress: Tailscale's interface or IPv6 range, never the CGNAT range alone
#[test]
fn is_tailnet_address_by_interface_or_ipv6_range_never_the_cgnat_range_alone() {
    let named = |name| Some((name, vec![]));
    type Case<'a> = (&'a str, &'a str, Option<(&'a str, Vec<InterfaceAddress>)>, bool);
    let cases: Vec<Case> = vec![
        ("tailscale0 on Linux", "100.80.44.62", named("tailscale0"), true),
        ("Tailscale on Windows", "100.101.7.3", named("Tailscale"), true),
        ("Tailscale IPv6, no interface known", "fd7a:115c:a1e0::8835:2c3f", None, true),
        ("Tailscale IPv6, bracketed with a zone", "[FD7A:115C:A1E0:ab12::1%utun4]", None, true),
        (
            "macOS utun carrying a Tailscale IPv6",
            "100.80.1.2",
            Some(("utun4", vec![on("100.80.1.2"), on("fd7a:115c:a1e0::1")])),
            true,
        ),
        (
            "Cloudflare WARP on a macOS utun",
            "100.96.0.5",
            Some(("utun3", vec![on("100.96.0.5"), on("2606:4700:110:8a1::1")])),
            false,
        ),
        ("Cloudflare WARP on its own interface", "100.96.0.5", named("CloudflareWARP"), false),
        ("a CGNAT address with no interface known", "100.64.0.7", None, false),
        ("a LAN address", "192.168.1.20", named("en0"), false),
        ("a ULA outside Tailscale's /48", "fd7a:115c:a1e1::1", None, false),
        ("the /48's first groups compressed away", "fd7a:115c::1", None, false),
    ];
    for (label, address, iface, expected) in &cases {
        let iface = iface.as_ref().map(|(name, addresses)| AddressInterface { name, addresses });
        assert_eq!(is_tailnet_address(address, iface), *expected, "{label}");
    }
}

/// tailnetAddressesOf: the tailnet addresses of a networkInterfaces() map, IPv4 first
#[test]
fn tailnet_addresses_of_a_network_interfaces_map_ipv4_first() {
    let entry = |address: &str, family: &str| InterfaceAddress { address: address.into(), family: Some(InterfaceFamily::Name(family.into())) };
    let found = tailnet_addresses_of(&IndexMap::from([
        ("lo".to_owned(), vec![entry("127.0.0.1", "IPv4")]),
        ("enp6s0".to_owned(), vec![entry("65.108.137.234", "IPv4")]),
        ("utun3".to_owned(), vec![entry("100.96.0.5", "IPv4")]),
        (
            "tailscale0".to_owned(),
            vec![
                entry("fd7a:115c:a1e0::8835:2c3f", "IPv6"),
                entry("fe80::c535:4f8d:1289:4490", "IPv6"),
                entry("100.80.44.62", "IPv4"),
            ],
        ),
    ]));
    let on_tailscale0 = |address: &str, family| TailnetInterfaceAddress { interface: "tailscale0".into(), address: address.into(), family };
    assert_eq!(found, [on_tailscale0("100.80.44.62", IpFamily::IPv4), on_tailscale0("fd7a:115c:a1e0::8835:2c3f", IpFamily::IPv6)]);
}

/// isTailnetHost: MagicDNS names and Tailscale IPv6 literals
#[test]
fn is_tailnet_host_magic_dns_names_and_ipv6_literals() {
    assert!(is_tailnet_host("ryzen7700.taila64f1b.ts.net"));
    assert!(is_tailnet_host("RYZEN7700.taila64f1b.ts.net."));
    assert!(is_tailnet_host("[fd7a:115c:a1e0::1]"));
    assert!(!is_tailnet_host("100.80.44.62"));
    assert!(!is_tailnet_host("orq.example.com"));
    assert!(!is_tailnet_host("ts.net.example.com"));
}
