//! Port of apps/daemon/src/repo-identities/safe-fetch.test.ts
use super::{HostnameProblem, SafeFetchError, UnsafeTestServer, check_request_url, hostname_problem, is_blocked_address, pinned_lookup};
use rt::dns::{LookupAddress, LookupOptions};

fn assert_blocked(addresses: &[&str], blocked: bool) {
    for ip in addresses {
        assert_eq!(is_blocked_address(ip), blocked, "{ip}");
    }
}

/// isBlockedAddress refuses every non-public IPv4 range
#[test]
fn refuses_every_non_public_ipv4_range() {
    let blocked = [
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "10.255.255.255",
        "100.64.0.1",
        "100.127.255.254",
        "100.100.100.200",
        "127.0.0.1",
        "127.255.0.9",
        "169.254.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.7",
        "203.0.113.9",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
    ];
    assert_blocked(&blocked, true);
}

/// isBlockedAddress allows public IPv4, including the neighbours of blocked ranges
#[test]
fn allows_public_ipv4_and_the_neighbours_of_blocked_ranges() {
    let allowed = [
        "8.8.8.8",
        "1.1.1.1",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.1",
        "172.15.255.255",
        "172.32.0.1",
        "192.167.1.1",
        "192.169.0.1",
        "198.17.255.255",
        "198.20.0.1",
        "223.255.255.255",
        "11.0.0.1",
        "126.255.255.255",
        "128.0.0.1",
        "169.253.1.1",
    ];
    assert_blocked(&allowed, false);
}

/// isBlockedAddress refuses every non-public IPv6 range
#[test]
fn refuses_every_non_public_ipv6_range() {
    let blocked = [
        "::",
        "::1",
        "[::1]",
        "::7f00:1",  // IPv4-compatible
        "::8.8.8.8", // deprecated IPv4-compatible, even with a public tail
        "fe80::1",
        "fe80::1%eth0",
        "febf::1",
        "fec0::1", // site-local
        "fc00::1",
        "fd12:3456::1",
        "fd00:ec2::254",
        "ff02::1",
        "ff0e::1",
        "100::1", // discard-only
        "2001:db8::1",
        "2001::1",      // Teredo
        "2001:2::1",    // benchmarking
        "3fff::1",      // documentation
        "64:ff9b:1::1", // local-use NAT64
    ];
    assert_blocked(&blocked, true);
}

/// isBlockedAddress unwraps IPv4 embedded in mapped, translated, NAT64 and 6to4 forms
#[test]
fn unwraps_embedded_ipv4() {
    let blocked = [
        "::ffff:127.0.0.1",
        "::ffff:7f00:1",
        "::FFFF:10.0.0.1",
        "::ffff:a9fe:a9fe", // 169.254.169.254
        "::ffff:192.168.0.1",
        "0:0:0:0:0:ffff:ac10:1",
        "::ffff:0:10.1.2.3", // IPv4-translated
        "64:ff9b::127.0.0.1",
        "64:ff9b::a00:1",
        "64:ff9b::a9fe:a9fe",
        "2002:7f00:1::",
        "2002:c0a8:101::1",
        "2002:a9fe:a9fe::1",
    ];
    assert_blocked(&blocked, true);
    assert_blocked(&["::ffff:8.8.8.8", "::ffff:808:808", "64:ff9b::8.8.8.8", "64:ff9b::5db8:d822", "2002:808:808::1"], false);
}

/// isBlockedAddress allows public IPv6 and refuses garbage
#[test]
fn allows_public_ipv6_and_refuses_garbage() {
    assert_blocked(&["2606:4700:4700::1111", "2a00:1450:4001:80b::200e", "2001:4860:4860::8888", "2400:cb00::1"], false);
    assert_blocked(&["", "localhost", "example.com", "1.2.3", "999.1.1.1", "::g", "1:2:3:4:5:6:7:8:9"], true);
}

/// hostnameProblem separates local names from malformed ones
#[test]
fn separates_local_names_from_malformed_ones() {
    for host in ["example.com", "xn--bcher-kva.example", "a_b.example.com"] {
        assert_eq!(hostname_problem(host), None, "{host}");
    }
    let local = [
        "localhost",
        "app.localhost",
        "printer.local",
        "db.internal",
        "metadata.google.internal",
        "metadata.goog",
        "router.home.arpa",
        "intranet",
    ];
    for host in local {
        assert_eq!(hostname_problem(host), Some(HostnameProblem::Local), "{host}");
    }
    let (long_label, long_name) = (format!("{}.com", "a".repeat(64)), format!("{}com", "a.".repeat(127)));
    for host in ["", "a..b.com", "-a.com", "a-.com", "a!b.com", &long_label, &long_name] {
        assert_eq!(hostname_problem(host), Some(HostnameProblem::Malformed), "{host}");
    }
}

/// checkRequestUrl allows only https to a plausible public name
#[test]
fn allows_only_https_to_a_plausible_public_name() {
    assert_eq!(check_request_url("https://example.com/a#frag", None).unwrap().href(), "https://example.com/a");
    let refused = [
        ("http://example.com/", "invalid-url"),
        ("ftp://example.com/", "invalid-url"),
        ("https://user:pw@example.com/", "invalid-url"),
        ("https://example.com:8443/", "invalid-url"),
        ("https://8.8.8.8/", "invalid-url"),
        ("https://127.0.0.1/", "blocked"),
        ("https://0x7f.1/", "blocked"),
        ("https://[::1]/", "blocked"),
        ("https://[::ffff:10.0.0.1]/", "blocked"),
        ("https://localhost/", "blocked"),
        ("https://metadata.google.internal/", "blocked"),
        ("https://intranet/", "blocked"),
        ("not a url", "invalid-url"),
    ];
    for (url, kind) in refused {
        let error = check_request_url(url, None).unwrap_err();
        assert_eq!(error.downcast_ref::<SafeFetchError>().unwrap().kind.as_str(), kind, "{url}");
    }
    let test_server = Some(UnsafeTestServer { port: 1 });
    assert_eq!(check_request_url("http://example.com/", test_server).unwrap().protocol(), "http:");
    assert!(check_request_url("https://example.com/", test_server).is_err());
}

/// pinnedLookup answers only the vetted host with only the vetted addresses
#[rt::test]
async fn pinned_lookup_answers_only_the_vetted_host_and_addresses() {
    let vetted = [
        LookupAddress { address: "93.184.216.34".to_owned(), family: 4 },
        LookupAddress { address: "2606:2800:220:1::1".to_owned(), family: 6 },
    ];
    let lookup = pinned_lookup("example.com", vetted.to_vec());
    let call = |host: &str, family: u8| lookup(host.to_owned(), LookupOptions { family, ..Default::default() });

    assert_eq!(call("example.com", 0).await.unwrap(), vetted);
    assert_eq!(call("EXAMPLE.com", 0).await.unwrap().first(), Some(&vetted[0]));
    assert_eq!(call("example.com", 6).await.unwrap(), vetted[1..]);
    let other = call("rebound.example.com", 0).await.unwrap_err();
    assert_eq!(other.code(), Some("ENOTFOUND"));
}
