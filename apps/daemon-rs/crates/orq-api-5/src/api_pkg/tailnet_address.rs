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

/// Whether `address` is in Tailscale's IPv6 range `fd7a:115c:a1e0::/48`.
pub fn is_tailscale_ipv6(address: &str) -> bool {
    todo!()
}

/// Whether an interface name is Tailscale's own (`tailscale0`, Windows' `Tailscale`).
pub fn is_tailscale_interface_name(name: &str) -> bool {
    todo!()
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
    todo!()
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
    todo!()
}

/// Whether a host a client dials (a URL's hostname, bracketed IPv6 allowed) is on the tailnet: a MagicDNS name (`*.ts.net`)
/// or a Tailscale IPv6 address. A bare `100.x.y.z` is not enough (see the module note).
pub fn is_tailnet_host(host: &str) -> bool {
    todo!()
}
