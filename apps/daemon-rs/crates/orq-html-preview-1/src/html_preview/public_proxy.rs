//! Port of apps/daemon/src/html-preview/public-proxy.ts
//!
//! The preview browser's only way out (design 2026-10-14 §2.1): a SOCKS5 proxy on loopback that connects to public addresses only.
//!
//! Ported from T3 Code (MIT): `apps/server/src/htmlRender/publicProxy.ts`, from Effect to plain Node.
//!
//! The headless Chromium that previews and measures agent pages sends every connection here (`--proxy-server=socks5://…`, loopback included). A target is
//! resolved HERE, every address it resolves to is checked, and the upstream socket connects only to those checked addresses, so a name that resolves to a
//! public address for the check and to a private one a moment later (DNS rebinding) still never reaches this machine or its networks. It carries bytes
//! only: HTTP, TLS and WebSockets pass through unchanged.
//!
//! Limit (S-M3): "this machine" is the local ranges below plus the addresses its interfaces hold. A host whose public address is NOT on an interface (behind
//! NAT, or with a cloud provider's elastic/floating IP) is reachable by a preview through that public address like any public server: a page can reach the
//! host's own public listeners (its reverse proxy, e.g. Caddy), and through them only what they serve without authentication (the daemon's routes behind it
//! require the bearer). Such an operator who wants the public address refused too can firewall the host from itself, or keep previews off (no
//! Chromium-family browser enabled).
use rt::{LocalBoxFuture, Promise, Result};
use std::rc::Rc;

/// One address of a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAddress {
    pub address: String,
    /// 4 or 6.
    pub family: i64,
}

/// This machine and its local networks, which a preview must never reach.
const LOCAL_IPV4_SUBNETS: &[(&str, u8)] = &[
    ("0.0.0.0", 8),      // "this network"
    ("10.0.0.0", 8),     // RFC 1918
    ("100.64.0.0", 10),  // carrier-grade NAT
    ("127.0.0.0", 8),    // loopback
    ("169.254.0.0", 16), // link-local, cloud metadata (169.254.169.254)
    ("172.16.0.0", 12),  // RFC 1918
    ("192.0.0.0", 24),   // IETF protocol assignments (incl. 192.0.0.192 metadata)
    ("192.168.0.0", 16), // RFC 1918
    ("198.18.0.0", 15),  // benchmarking
    ("224.0.0.0", 3),    // multicast and reserved
];
/// Also the IPv6 ranges that carry an IPv4 address a translator may route to without checking it: IPv4-compatible, local-use NAT64, and Teredo; plus
/// unique-local (fd00::/8 holds AWS's fd00:ec2::254 metadata), link-local and multicast.
const LOCAL_IPV6_SUBNETS: &[(&str, u8)] = &[("::", 96), ("64:ff9b:1::", 48), ("2001::", 32), ("fc00::", 7), ("fe80::", 10), ("ff00::", 8)];
const NAT64_SUBNET: (&str, u8) = ("64:ff9b::", 96);
const SIX_TO_FOUR_SUBNET: (&str, u8) = ("2002::", 16);

/// Whether `address` belongs to a local network or to this machine itself, including a public address one of its interfaces holds. Both lists match
/// IPv4-mapped IPv6 (`::ffff:a.b.c.d`) against their IPv4 entries.
pub fn is_local_address(address: &str, family: i64) -> bool {
    todo!()
}

/// `host` → its addresses; a failure counts as none.
pub type ResolveHost = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Vec<ResolvedAddress>>>>;

/// Options of [`start_public_proxy`] and [`public_addresses`].
#[derive(Clone, Default)]
pub struct PublicProxyOptions {
    /// Name resolution; c-ares (see [`create_dns_resolver`]) by default. Tests inject one.
    pub resolve: Option<ResolveHost>,
    /// Whether an address is off limits, `(address, family)`; [`is_local_address`] by default.
    pub blocked: Option<Rc<dyn Fn(&str, i64) -> bool>>,
    /// The DNS servers the default resolver asks (`host[:port]`); the system's by default. For tests.
    pub dns_servers: Option<Vec<String>>,
    /// A name answers within this, or not at all (default 5 s, the wait for a lookup slot included).
    pub lookup_timeout_ms: Option<i64>,
}

const LOOKUP_TIMEOUT_MS: i64 = 5_000;
/// At most this many lookups of one proxy in flight; the rest wait their turn.
const MAX_CONCURRENT_LOOKUPS: usize = 4;
/// And at most this many waiting; past it a name is refused outright.
const MAX_WAITING_LOOKUPS: usize = 64;

/// What [`create_dns_resolver`] makes.
pub trait DnsResolver {
    /// The host's addresses, none when it does not resolve in time. The lookup starts at once.
    fn resolve(&self, host: &str) -> Promise<Vec<ResolvedAddress>>;
    /// Cancels every query still in flight (each answers nothing).
    fn close(&self);
}

/// Options of [`create_dns_resolver`].
#[derive(Clone, Debug, Default)]
pub struct DnsResolverOptions {
    /// The system's by default.
    pub servers: Option<Vec<String>>,
    pub timeout_ms: Option<i64>,
}

/// Name resolution on c-ares (`dns.promises.Resolver`), never `dns.lookup`: getaddrinfo cannot be cancelled, and in Node ran on the pool every file
/// operation shares. It reads no hosts file: harmless, since the proxy connects only to addresses it checked, and a name a hosts file maps is local more
/// often than not. Bounded: [`MAX_CONCURRENT_LOOKUPS`] at once, a per-lookup timeout, all cancelled on close. Fails on a server that is no address.
pub fn create_dns_resolver(options: DnsResolverOptions) -> Result<Rc<dyn DnsResolver>> {
    todo!()
}

/// The addresses to connect to for `host`, or `None` when it resolves to nothing or ANY address it resolves to is blocked. The caller connects only to
/// addresses checked here. Without `options.resolve` only an IP literal has an address.
pub async fn public_addresses(host: &str, options: &PublicProxyOptions) -> Option<Vec<ResolvedAddress>> {
    todo!()
}

/// The SOCKS5 (RFC 1928) reply "refused by rule".
pub const SOCKS_REFUSED_BY_RULE: u8 = 2;

/// What a client may send before its tunnel opens; a TLS hello fits easily.
const MAX_EARLY_BYTES: usize = 64 * 1024;

/// A running proxy. Dropping it does not close it.
pub trait PublicProxy {
    fn port(&self) -> u16;
    /// Cancels its lookups, destroys its sockets and stops listening; starts at once.
    fn close(&self) -> Promise<()>;
}

/// Starts the proxy on `127.0.0.1:<ephemeral>`. Chrome's own Local Network Access misses some requests (speculation-rules prefetches, for one); nothing
/// misses this.
pub async fn start_public_proxy(options: PublicProxyOptions) -> Result<Rc<dyn PublicProxy>> {
    todo!()
}
