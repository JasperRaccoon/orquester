//! Port of packages/api/src/tailnet-address.test.ts
use super::*;

/// isTailnetHost: MagicDNS names and Tailscale IPv6 literals
#[test]
fn is_tailnet_host_magic_dns_names_and_ipv6_literals() {
    assert!(is_tailnet_host("ryzen7700.taila64f1b.ts.net"));
    assert!(is_tailnet_host("RYZEN7700.taila64f1b.ts.net."));
    assert!(is_tailnet_host("[fd7a:115c:a1e0::1]"));
    assert!(is_tailnet_host("[FD7A:115C:A1E0:ab12::1%utun4]"));
    assert!(!is_tailnet_host("fd7a:115c:a1e1::1"), "a ULA outside Tailscale's /48");
    assert!(!is_tailnet_host("fd7a:115c::1"), "the /48's first groups compressed away");
    assert!(!is_tailnet_host("100.80.44.62"));
    assert!(!is_tailnet_host("orq.example.com"));
    assert!(!is_tailnet_host("ts.net.example.com"));
}
