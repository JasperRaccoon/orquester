//! Port of packages/api/src/tailnet-address.ts
//!
//! Telling a Tailscale (tailnet) address from any other (spec
//! docs/superpowers/specs/2026-11-22-tailnet-machines-and-agent-ssh-design.md §4.7.5). Everywhere Orquester labels an address as
//! tailnet uses these helpers.
//!
//! An address is tailnet when:
//! - it is in Tailscale's IPv6 range `fd7a:115c:a1e0::/48` (only Tailscale hands those out), or
//! - it sits on an interface named `tailscale*` (Linux, Windows), or
//! - it sits on a `utun*` interface (macOS) that also carries a Tailscale IPv6 address.
//!
//! `100.64.0.0/10` alone is NOT enough: that CGNAT range is shared with other VPNs (Cloudflare WARP hands out `100.96.x.y` on its own
//! `utun`/`CloudflareWARP` interface) and with carrier NAT. Host names under `.ts.net` are MagicDNS names, so tailnet too.
//!
//! Pure: the daemon passes `os.networkInterfaces()`, a client passes the host it dials.

use indexmap::IndexMap;
use rt::os::NetworkInterfaceInfo;
use serde::{Deserialize, Serialize};

/// Tailscale's IPv6 ULA prefix (`fd7a:115c:a1e0::/48`), as its first three 16-bit groups.
pub const TAILSCALE_IPV6_PREFIX: &str = "fd7a:115c:a1e0::/48";

const TAILSCALE_IPV6_GROUPS: [u16; 3] = [0xfd7a, 0x115c, 0xa1e0];

/// The 8 groups of an IPv6 address (brackets and a `%zone` allowed), or null when it is not one.
fn ipv6_groups(text: &str) -> Option<Vec<u16>> {
    let mut value = rt::str16::trim(text);
    if let Some(inner) = value.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        value = inner;
    }
    if let Some((address, _zone)) = value.split_once('%') {
        value = address;
    }
    if !value.contains(':') {
        return None;
    }
    // An embedded IPv4 tail (`::ffff:1.2.3.4`) counts as two groups.
    let mut value = value.to_owned();
    let v4 = rt::re!(r"(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$").exec(&value).map(|found| {
        let bytes = [1, 2, 3, 4].map(|group| found.str(group).parse::<u16>().unwrap_or(u16::MAX));
        (found.start(), bytes)
    });
    if let Some((start, bytes)) = v4 {
        if bytes.iter().any(|&byte| byte > 255) {
            return None;
        }
        value.truncate(start);
        value.push_str(&format!("{:x}:{:x}", (bytes[0] << 8) | bytes[1], (bytes[2] << 8) | bytes[3]));
    }
    let halves: Vec<&str> = value.split("::").collect();
    let parse = |part: &str| -> Option<Vec<u16>> {
        if part.is_empty() {
            return Some(Vec::new());
        }
        let group = |group: &str| rt::re!(r"^[0-9a-f]{1,4}$", "i").test(group).then(|| u16::from_str_radix(group, 16).ok()).flatten();
        part.split(':').map(group).collect()
    };
    match halves[..] {
        [whole] => parse(whole).filter(|groups| groups.len() == 8),
        [head, tail] => {
            let (mut groups, tail) = (parse(head)?, parse(tail)?);
            if groups.len() + tail.len() > 7 {
                return None;
            }
            groups.resize(8 - tail.len(), 0);
            groups.extend(tail);
            Some(groups)
        }
        _ => None,
    }
}

/// Whether `address` is in Tailscale's IPv6 range `fd7a:115c:a1e0::/48`.
pub fn is_tailscale_ipv6(address: &str) -> bool {
    ipv6_groups(address).is_some_and(|groups| groups.starts_with(&TAILSCALE_IPV6_GROUPS))
}

/// Whether an interface name is Tailscale's own (`tailscale0`, Windows' `Tailscale`).
pub fn is_tailscale_interface_name(name: &str) -> bool {
    rt::re!(r"^tailscale", "i").test(rt::str16::trim(name))
}

/// One interface address, as `os.networkInterfaces()` lists them.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct InterfaceAddress {
    pub address: String,
    pub family: Option<InterfaceFamily>,
}

/// TS `string | number`: Node has said both `"IPv6"` and `6`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterfaceFamily {
    Name(String),
    Number(i64),
}

impl From<&NetworkInterfaceInfo> for InterfaceAddress {
    fn from(info: &NetworkInterfaceInfo) -> Self {
        InterfaceAddress { address: info.address.clone(), family: Some(InterfaceFamily::Name(info.family.clone())) }
    }
}

/// `rt::os::network_interfaces()` as [`tailnet_addresses_of`] takes it.
pub fn interface_addresses(interfaces: &IndexMap<String, Vec<NetworkInterfaceInfo>>) -> IndexMap<String, Vec<InterfaceAddress>> {
    interfaces.iter().map(|(name, entries)| (name.clone(), entries.iter().map(InterfaceAddress::from).collect())).collect()
}

/// The interface an address sits on: its name and every address on it (empty when not known).
#[derive(Clone, Copy, Debug, Default)]
pub struct AddressInterface<'a> {
    pub name: &'a str,
    pub addresses: &'a [InterfaceAddress],
}

/// Whether `address` is a tailnet address. Give the interface it sits on (`interfaceName`, and every address on that
/// interface) when known: without them only the Tailscale IPv6 range counts.
pub fn is_tailnet_address(address: &str, iface: Option<AddressInterface<'_>>) -> bool {
    if is_tailscale_ipv6(address) {
        return true;
    }
    let Some(iface) = iface else { return false };
    if is_tailscale_interface_name(iface.name) {
        return true;
    }
    // macOS names every tunnel utunN: Tailscale's is the one that also carries a Tailscale IPv6.
    rt::re!(r"^utun\d*$", "i").test(rt::str16::trim(iface.name)) && iface.addresses.iter().any(|entry| is_tailscale_ipv6(&entry.address))
}

rt::string_enum! {
    /// [`TailnetInterfaceAddress::family`].
    pub enum IpFamily { IPv4 = "IPv4", IPv6 = "IPv6" }
}
default_is!(IpFamily::IPv4);

/// A tailnet address of this machine, with the interface it was found on.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetInterfaceAddress {
    pub interface: String,
    pub address: String,
    pub family: IpFamily,
}

/// The tailnet addresses in an `os.networkInterfaces()` map, IPv4 first, link-local addresses left out (they are the
/// interface's own, not the tailnet's).
pub fn tailnet_addresses_of(interfaces: &IndexMap<String, Vec<InterfaceAddress>>) -> Vec<TailnetInterfaceAddress> {
    let mut found = Vec::new();
    for (name, addresses) in interfaces {
        for entry in addresses {
            let says_ipv6 = match &entry.family {
                Some(InterfaceFamily::Name(family)) => family == "IPv6",
                Some(InterfaceFamily::Number(family)) => *family == 6,
                None => false,
            };
            let family = if says_ipv6 || entry.address.contains(':') { IpFamily::IPv6 } else { IpFamily::IPv4 };
            if family == IpFamily::IPv6 && rt::re!(r"^fe80:", "i").test(&entry.address) {
                continue;
            }
            if is_tailnet_address(&entry.address, Some(AddressInterface { name, addresses })) {
                found.push(TailnetInterfaceAddress { interface: name.clone(), address: entry.address.clone(), family });
            }
        }
    }
    found.sort_by_key(|entry| entry.family == IpFamily::IPv6);
    found
}

/// Whether a host a client dials (a URL's hostname, bracketed IPv6 allowed) is on the tailnet: a MagicDNS name (`*.ts.net`)
/// or a Tailscale IPv6 address. A bare `100.x.y.z` is not enough (see the module note).
pub fn is_tailnet_host(host: &str) -> bool {
    let name = rt::str16::trim(host).to_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    name.ends_with(".ts.net") || is_tailscale_ipv6(name)
}

#[cfg(test)]
#[path = "tailnet_address_test.rs"]
mod tailnet_address_test;
