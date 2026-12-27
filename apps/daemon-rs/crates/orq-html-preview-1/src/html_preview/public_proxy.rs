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
use rt::buffer;
use rt::dns::{LookupAddress, Resolver, ResolverOptions};
use rt::events::Subscription;
use rt::net::{self, BlockList, ConnectOptions, Family, Server, ServerOptions, Socket};
use rt::promise::Deferred;
use rt::stream::Bytes;
use rt::time::{Timer, set_timeout};
use rt::{LocalBoxFuture, Promise, Result, os};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::net::Ipv6Addr;
use std::rc::{Rc, Weak};

#[cfg(test)]
#[path = "public_proxy_test.rs"]
mod public_proxy_test;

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

fn block_list(ipv4: &[(&str, u8)], ipv6: &[(&str, u8)]) -> BlockList {
    let list = BlockList::new();
    for (subnets, family) in [(ipv4, Family::Ipv4), (ipv6, Family::Ipv6)] {
        for (network, prefix) in subnets {
            list.add_subnet(network, *prefix, family).unwrap_or_else(|error| unreachable!("a constant subnet: {error}"));
        }
    }
    list
}

struct Lists {
    local: BlockList,
    nat64: BlockList,
    six_to_four: BlockList,
}
thread_local!(static LISTS: Lists = Lists {
    local: block_list(LOCAL_IPV4_SUBNETS, LOCAL_IPV6_SUBNETS),
    nat64: block_list(&[], &[NAT64_SUBNET]),
    six_to_four: block_list(&[], &[SIX_TO_FOUR_SUBNET]),
});

/// The IPv4 address a NAT64 or 6to4 address stands for, which a translator will route to, so it is checked as well. Public NAT64 targets stay reachable,
/// as on IPv6-only networks.
fn embedded_ipv4(address: &str) -> Option<String> {
    let at = LISTS.with(|lists| {
        if lists.nat64.check(address, Family::Ipv6) {
            Some(6)
        } else {
            lists.six_to_four.check(address, Family::Ipv6).then_some(1)
        }
    })?;
    let groups = address.split('%').next()?.parse::<Ipv6Addr>().ok()?.segments();
    let ([a, b], [c, d]) = (groups[at].to_be_bytes(), groups[at + 1].to_be_bytes());
    Some(format!("{a}.{b}.{c}.{d}"))
}

/// The addresses this machine's interfaces hold right now.
fn own_addresses() -> BlockList {
    let own = BlockList::new();
    for entry in os::network_interfaces().values().flatten() {
        // Every one is an address: `getifaddrs` gave it.
        _ = own.add_address(&entry.address, if entry.family == "IPv6" { Family::Ipv6 } else { Family::Ipv4 });
    }
    own
}

/// Whether `address` belongs to a local network or to this machine itself, including a public address one of its interfaces holds. Both lists match
/// IPv4-mapped IPv6 (`::ffff:a.b.c.d`) against their IPv4 entries.
pub fn is_local_address(address: &str, family: i64) -> bool {
    let kind = if family == 6 { Family::Ipv6 } else { Family::Ipv4 };
    if LISTS.with(|lists| lists.local.check(address, kind)) || own_addresses().check(address, kind) {
        return true;
    }
    family == 6 && embedded_ipv4(address).is_some_and(|embedded| is_local_address(&embedded, 4))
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
    let timeout_ms = options.timeout_ms.unwrap_or(LOOKUP_TIMEOUT_MS);
    let resolver = Resolver::new(ResolverOptions { timeout: Some(1.max((timeout_ms + 1) / 2)), tries: Some(2) });
    if let Some(servers) = &options.servers {
        resolver.set_servers(servers)?;
    }
    Ok(Rc::new_cyclic(|me| CaresResolver {
        me: me.clone(),
        resolver,
        timeout_ms,
        active: Cell::new(0),
        waiting: RefCell::default(),
        closed: Cell::new(false),
    }))
}

/// One name asked for.
struct Lookup {
    host: String,
    answer: Deferred<Vec<ResolvedAddress>>,
    timer: RefCell<Option<Timer>>,
}
impl Lookup {
    fn finish(&self, addresses: Vec<ResolvedAddress>) {
        let timer = self.timer.take();
        if let Some(timer) = timer {
            timer.clear();
        }
        self.answer.resolve(addresses);
    }
}

struct CaresResolver {
    /// For the lookups, which run on by themselves.
    me: Weak<Self>,
    resolver: Resolver,
    timeout_ms: i64,
    active: Cell<usize>,
    /// Lookups waiting for a slot.
    waiting: RefCell<VecDeque<Rc<Lookup>>>,
    closed: Cell<bool>,
}
impl CaresResolver {
    fn start(self: Rc<Self>, lookup: Rc<Lookup>) {
        self.active.set(self.active.get() + 1);
        rt::spawn(async move {
            let addresses = look_up(&self.resolver, &lookup.host).await;
            self.active.set(self.active.get() - 1);
            let next = self.waiting.borrow_mut().pop_front();
            if let Some(next) = next {
                self.start(next);
            }
            lookup.finish(addresses);
        })
        .detach();
    }
}

async fn look_up(resolver: &Resolver, host: &str) -> Vec<ResolvedAddress> {
    let (four, six) = ((resolver.clone(), host.to_owned()), (resolver.clone(), host.to_owned()));
    let ipv4 = rt::spawn(async move { four.0.resolve4(&four.1).await });
    let ipv6 = rt::spawn(async move { six.0.resolve6(&six.1).await });
    let mut found = Vec::new();
    for (answer, family) in [(ipv4, 4), (ipv6, 6)] {
        found.extend(answer.await.unwrap_or_default().into_iter().map(|address| ResolvedAddress { address, family }));
    }
    found
}

impl DnsResolver for CaresResolver {
    fn resolve(&self, host: &str) -> Promise<Vec<ResolvedAddress>> {
        let lookup = Rc::new(Lookup { host: host.to_owned(), answer: Deferred::new(), timer: RefCell::default() });
        let answer = lookup.answer.promise();
        let Some(me) = self.me.upgrade().filter(|me| !me.closed.get()) else {
            lookup.finish(Vec::new());
            return answer;
        };
        let (resolver, late) = (self.me.clone(), lookup.clone());
        let timer = set_timeout(self.timeout_ms, move || {
            if let Some(resolver) = resolver.upgrade() {
                resolver.waiting.borrow_mut().retain(|waiting| !Rc::ptr_eq(waiting, &late));
            }
            late.finish(Vec::new());
        });
        *lookup.timer.borrow_mut() = Some(timer);
        if self.active.get() < MAX_CONCURRENT_LOOKUPS {
            me.start(lookup);
        } else if self.waiting.borrow().len() < MAX_WAITING_LOOKUPS {
            self.waiting.borrow_mut().push_back(lookup);
        } else {
            lookup.finish(Vec::new());
        }
        answer
    }
    fn close(&self) {
        self.closed.set(true);
        // Every waiting lookup answers now (and clears its timer): nothing waits past close.
        let waiting = self.waiting.take();
        for lookup in waiting {
            lookup.finish(Vec::new());
        }
        self.resolver.cancel();
    }
}

/// Names that are this machine by definition (RFC 6761), refused unresolved.
fn is_localhost_name(host: &str) -> bool {
    let name = host.to_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    name == "localhost" || name.ends_with(".localhost")
}

/// The addresses to connect to for `host`, or `None` when it resolves to nothing or ANY address it resolves to is blocked. The caller connects only to
/// addresses checked here. Without `options.resolve` only an IP literal has an address.
pub async fn public_addresses(host: &str, options: &PublicProxyOptions) -> Option<Vec<ResolvedAddress>> {
    // A bracketed or zone-scoped IPv6 literal is still a literal.
    let literal = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(host);
    let family = i64::from(net::is_ip(literal));
    if family == 0 && is_localhost_name(host) {
        return None;
    }
    let addresses = if family != 0 {
        vec![ResolvedAddress { address: literal.to_owned(), family }]
    } else if let Some(resolve) = &options.resolve {
        resolve(host.to_owned()).await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let blocked = |found: &ResolvedAddress| match &options.blocked {
        Some(blocked) => blocked(&found.address, found.family),
        None => is_local_address(&found.address, found.family),
    };
    if addresses.is_empty() || addresses.iter().any(blocked) { None } else { Some(addresses) }
}

/// SOCKS5 (RFC 1928) replies: success, refused by rule, host unreachable, command unsupported.
fn reply(code: u8) -> [u8; 10] {
    [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

/// The SOCKS5 (RFC 1928) reply "refused by rule".
pub const SOCKS_REFUSED_BY_RULE: u8 = 2;

/// What a client may send before its tunnel opens; a TLS hello fits easily.
const MAX_EARLY_BYTES: usize = 64 * 1024;

/// Answers and closes; anything the client sent after its request is dropped.
fn refuse(client: &Socket, code: u8) {
    let gone = client.clone();
    client.end_with_cb(&reply(code)[..], move |_| gone.destroy());
}

struct SocksRequest {
    command: u8,
    host: String,
    port: u16,
    rest: Vec<u8>,
}

enum ReadRequest {
    Request(SocksRequest),
    /// More bytes are needed.
    Short,
    Invalid,
}

/// The CONNECT target in a complete SOCKS5 request.
fn read_request(data: &[u8]) -> ReadRequest {
    let &[version, command, reserved, kind, name_length, ..] = data else { return ReadRequest::Short };
    // Version 5, reserved byte 0.
    if version != 5 || reserved != 0 {
        return ReadRequest::Invalid;
    }
    let end = match kind {
        1 => 10,
        3 => 7 + usize::from(name_length),
        4 => 22,
        _ => return ReadRequest::Invalid,
    };
    let Some(request) = data.get(..end) else { return ReadRequest::Short };
    let word = |at: usize| u16::from_be_bytes([request[at], request[at + 1]]);
    let host = match kind {
        1 => request[4..8].iter().map(u8::to_string).collect::<Vec<_>>().join("."),
        3 => buffer::to_latin1(&request[5..end - 2]),
        _ => (0..8).map(|index| format!("{:x}", word(4 + index * 2))).collect::<Vec<_>>().join(":"),
    };
    ReadRequest::Request(SocksRequest { command, host, port: word(end - 2), rest: data[end..].to_vec() })
}

/// The proxy's open sockets, both sides.
#[derive(Default)]
struct Sockets {
    next: Cell<u64>,
    open: RefCell<HashMap<u64, Socket>>,
}
impl Sockets {
    fn track(self: &Rc<Self>, socket: &Socket) {
        let id = self.next.replace(self.next.get() + 1);
        self.open.borrow_mut().insert(id, socket.clone());
        let me = self.clone();
        socket.on_close(move || {
            let gone = me.open.borrow_mut().remove(&id);
            drop(gone);
        });
        let failed = socket.clone();
        socket.on_error(move |_| failed.destroy());
    }

    fn destroy_all(&self) {
        let open: Vec<Socket> = self.open.borrow().values().cloned().collect();
        open.iter().for_each(|socket| socket.destroy());
    }
}

/// One client, from its greeting to its tunnel. (A socket lets go of its listeners once it closed, so nothing here keeps it alive.)
struct Client {
    socket: Socket,
    sockets: Rc<Sockets>,
    checks: Rc<PublicProxyOptions>,
    /// What was sent and not read yet.
    data: RefCell<Vec<u8>>,
    greeted: Cell<bool>,
    /// What came after the request, before the tunnel opens.
    early: RefCell<Vec<Bytes>>,
    early_bytes: Cell<usize>,
    reading: RefCell<Option<Subscription>>,
}
impl Client {
    fn on_data(self: &Rc<Self>, chunk: &[u8]) {
        let mut greeting = 0;
        let request = {
            let mut data = self.data.borrow_mut();
            data.extend_from_slice(chunk);
            if data.len() > MAX_EARLY_BYTES {
                drop(data);
                self.socket.destroy();
                return;
            }
            if !self.greeted.get() {
                let Some(methods) = data.get(1).and_then(|count| data.get(2..2 + usize::from(*count))) else { return };
                // Version 5, offering "no authentication".
                if data[0] != 5 || !methods.contains(&0) {
                    drop(data);
                    self.socket.end_with(&[5u8, 0xff][..]);
                    return;
                }
                greeting = 2 + methods.len();
                data.drain(..greeting);
            }
            read_request(&data)
        };
        if greeting > 0 {
            self.greeted.set(true);
            self.socket.write(&[5u8, 0][..]);
        }
        if matches!(request, ReadRequest::Short) {
            return;
        }
        self.stop_reading();
        match request {
            ReadRequest::Request(request) if request.command == 1 && request.port != 0 => self.connect(request),
            _ => refuse(&self.socket, 7),
        }
    }

    fn stop_reading(&self) {
        let reading = self.reading.take();
        if let Some(reading) = reading {
            reading.off();
        }
    }

    fn connect(self: &Rc<Self>, request: SocksRequest) {
        // Keeps reading while the target resolves, so a client that leaves is noticed, and holds what it sends early up to a small cap.
        self.early_bytes.set(request.rest.len());
        self.early.borrow_mut().push(request.rest.into());
        let me = self.clone();
        let holding = self.socket.on_data(move |chunk| {
            me.early_bytes.set(me.early_bytes.get() + chunk.len());
            if me.early_bytes.get() > MAX_EARLY_BYTES {
                me.socket.destroy();
                return;
            }
            me.early.borrow_mut().push(chunk.clone());
        });
        *self.reading.borrow_mut() = Some(holding);
        let me = self.clone();
        rt::spawn(async move {
            let addresses = public_addresses(&request.host, &me.checks).await;
            if me.socket.destroyed() {
                return;
            }
            me.stop_reading();
            match addresses {
                Some(addresses) => me.tunnel(request.host, request.port, &addresses),
                None => refuse(&me.socket, SOCKS_REFUSED_BY_RULE),
            }
        })
        .detach();
    }

    fn tunnel(self: &Rc<Self>, host: String, port: u16, addresses: &[ResolvedAddress]) {
        let client = &self.socket;
        client.pause();
        // Every checked address is tried, IPv6 and IPv4 alike; a name goes through `lookup`, which hands back only the checked addresses.
        let checked: Vec<_> = addresses.iter().map(|found| LookupAddress { address: found.address.clone(), family: found.family as u8 }).collect();
        let upstream = net::connect(ConnectOptions {
            host: Some(host),
            port,
            auto_select_family: Some(true),
            lookup: Some(Rc::new(move |_host, _options| {
                let checked = checked.clone();
                Box::pin(async move { Ok(checked) })
            })),
            ..Default::default()
        });
        self.sockets.track(&upstream);
        let connected = Rc::new(Cell::new(false));
        let (me, up, open) = (self.clone(), upstream.clone(), connected.clone());
        upstream.once_connect(move || {
            open.set(true);
            me.socket.write(&reply(0)[..]);
            for chunk in me.early.take() {
                up.write(chunk);
            }
            up.pipe(&me.socket);
            me.socket.pipe(&up);
            me.socket.resume();
        });
        // Unreachable before the tunnel opens: say so; after, the close ends both.
        let unreachable = client.clone();
        upstream.once_error(move |_| {
            if !connected.get() && !unreachable.destroyed() {
                refuse(&unreachable, 4);
            }
        });
        let (ended, up) = (client.clone(), upstream.clone());
        upstream.on_close(move || ended.destroy());
        client.on_close(move || up.destroy());
    }
}

/// A running proxy. Dropping it does not close it.
pub trait PublicProxy {
    fn port(&self) -> u16;
    /// Cancels its lookups, destroys its sockets and stops listening; starts at once.
    fn close(&self) -> Promise<()>;
}

/// Starts the proxy on `127.0.0.1:<ephemeral>`. Chrome's own Local Network Access misses some requests (speculation-rules prefetches, for one); nothing
/// misses this.
pub async fn start_public_proxy(options: PublicProxyOptions) -> Result<Rc<dyn PublicProxy>> {
    let mut checks = options.clone();
    let mut dns = None;
    if checks.resolve.is_none() {
        let resolver = create_dns_resolver(DnsResolverOptions { servers: options.dns_servers, timeout_ms: options.lookup_timeout_ms })?;
        let lookups = resolver.clone();
        checks.resolve = Some(Rc::new(move |host| {
            let answer = lookups.resolve(&host);
            Box::pin(async move { Ok(answer.await) })
        }));
        dns = Some(resolver);
    }
    let checks = Rc::new(checks);
    let sockets = Rc::<Sockets>::default();
    let tracked = sockets.clone();
    let server = net::create_server(ServerOptions::default(), move |socket| {
        tracked.track(socket);
        let client = Rc::new(Client {
            socket: socket.clone(),
            sockets: tracked.clone(),
            checks: checks.clone(),
            data: RefCell::default(),
            greeted: Cell::default(),
            early: RefCell::default(),
            early_bytes: Cell::default(),
            reading: RefCell::default(),
        });
        let me = client.clone();
        *client.reading.borrow_mut() = Some(socket.on_data(move |chunk| me.on_data(chunk)));
    });
    // A failure to listen fails this preview; once listening, a server error must not be an unhandled one either.
    server.on_error(|_| {});
    if let Err(error) = server.listen((0, "127.0.0.1")).await {
        if let Some(dns) = dns {
            dns.close();
        }
        return Err(error);
    }
    Ok(Rc::new(RunningProxy { port: server.port(), server, dns, sockets }))
}

struct RunningProxy {
    port: u16,
    server: Server,
    dns: Option<Rc<dyn DnsResolver>>,
    sockets: Rc<Sockets>,
}
impl PublicProxy for RunningProxy {
    fn port(&self) -> u16 {
        self.port
    }
    fn close(&self) -> Promise<()> {
        if let Some(dns) = &self.dns {
            dns.close();
        }
        self.sockets.destroy_all();
        let closed = self.server.close();
        rt::spawn(async move { _ = closed.await })
    }
}
