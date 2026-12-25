//! `node:dns`: `lookup` (getaddrinfo, off the event loop) and `Resolver` (DNS queries of its own, as c-ares).
use crate::errors::coded;
use crate::net::ip::{is_ip, is_ipv4, is_ipv6};
use rt_core::promise::Deferred;
use rt_core::{Error, LocalBoxFuture, Result, blocking};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::ffi::CString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// `{ address, family }`: family is 4 or 6.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupAddress {
    pub address: String,
    pub family: u8,
}
impl From<IpAddr> for LookupAddress {
    fn from(a: IpAddr) -> Self {
        Self { address: a.to_string(), family: if a.is_ipv4() { 4 } else { 6 } }
    }
}

/// `dns.lookup` options. The order is always the resolver's (`verbatim`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LookupOptions {
    /// 4, 6, or 0 for both.
    pub family: u8,
    /// `hints: dns.ADDRCONFIG`: only families this machine has an address of (`net.connect` sets it).
    pub addrconfig: bool,
}

/// `net`'s `LookupFunction`: how `net.connect` resolves a name. Always answers every address (`all: true`), in order.
pub type LookupFunction = Rc<dyn Fn(String, LookupOptions) -> LocalBoxFuture<'static, Result<Vec<LookupAddress>>>>;

/// `dns.promises.lookup(host, { all: true, verbatim: true })`.
pub async fn lookup_all(host: &str) -> Result<Vec<LookupAddress>> {
    lookup_with(host, LookupOptions::default()).await
}
/// `dns.promises.lookup(host, { family })`: the first address.
pub async fn lookup(host: &str, options: LookupOptions) -> Result<LookupAddress> {
    let found = lookup_with(host, options).await?;
    found.into_iter().next().ok_or_else(|| lookup_error("ENOTFOUND", -3008, host))
}
/// Every address of `host`; `getaddrinfo ENOTFOUND host` when it has none. An IP literal answers itself.
pub async fn lookup_with(host: &str, options: LookupOptions) -> Result<Vec<LookupAddress>> {
    if host.is_empty() {
        return Ok(vec![]);
    }
    if is_ip(host) != 0 {
        return Ok(vec![LookupAddress { address: host.into(), family: is_ip(host) }]);
    }
    let ascii = to_ascii(host);
    let Ok(name) = CString::new(ascii.as_str()) else {
        return Err(lookup_error("ENOTFOUND", -3008, host));
    };
    if ascii.len() > 255 {
        return Err(lookup_error("EINVAL", -libc::EINVAL as i64, host));
    }
    let found = blocking(move || Ok(getaddrinfo(&name, options))).await?;
    found.map_err(|(code, errno)| lookup_error(code, errno, host))
}

fn lookup_error(code: &str, errno: i64, host: &str) -> Error {
    Error::new(format!("getaddrinfo {code} {host}")).with_code(code).with_prop("errno", errno).with_prop("syscall", "getaddrinfo").with_prop("hostname", host)
}

fn getaddrinfo(name: &CString, options: LookupOptions) -> std::result::Result<Vec<LookupAddress>, (&'static str, i64)> {
    unsafe {
        let mut hints: libc::addrinfo = std::mem::zeroed();
        hints.ai_family = match options.family {
            4 => libc::AF_INET,
            6 => libc::AF_INET6,
            _ => libc::AF_UNSPEC,
        };
        hints.ai_socktype = libc::SOCK_STREAM;
        if options.addrconfig {
            hints.ai_flags = libc::AI_ADDRCONFIG;
        }
        let mut list: *mut libc::addrinfo = std::ptr::null_mut();
        let code = libc::getaddrinfo(name.as_ptr(), std::ptr::null(), &hints, &mut list);
        if code != 0 {
            #[cfg(target_os = "linux")]
            if matches!(code, -9 | libc::EAI_NODATA) {
                // -9: EAI_ADDRFAMILY, which the libc crate leaves out.
                return Err(("ENOTFOUND", -3007));
            }
            return Err(match code {
                libc::EAI_NONAME => ("ENOTFOUND", -3008),
                libc::EAI_AGAIN => ("EAI_AGAIN", -3001),
                libc::EAI_FAIL => ("EAI_FAIL", -3004),
                libc::EAI_FAMILY => ("EAI_FAMILY", -3005),
                libc::EAI_MEMORY => ("EAI_MEMORY", -3006),
                libc::EAI_SERVICE => ("EAI_SERVICE", -3010),
                libc::EAI_SOCKTYPE => ("EAI_SOCKTYPE", -3011),
                libc::EAI_BADFLAGS => ("EAI_BADFLAGS", -3002),
                _ => ("ENOTFOUND", -3008),
            });
        }
        let mut out: Vec<LookupAddress> = Vec::new();
        let mut at = list;
        while !at.is_null() {
            let info = &*at;
            let ip = match info.ai_family {
                libc::AF_INET => Some(IpAddr::V4(Ipv4Addr::from(u32::from_be((*info.ai_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr)))),
                libc::AF_INET6 => Some(IpAddr::V6(Ipv6Addr::from((*info.ai_addr.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr))),
                _ => None,
            };
            if let Some(ip) = ip {
                let mut found = LookupAddress::from(ip);
                if info.ai_family == libc::AF_INET6 {
                    let scope = (*info.ai_addr.cast::<libc::sockaddr_in6>()).sin6_scope_id;
                    if scope != 0 {
                        found.address.push_str(&format!("%{scope}"));
                    }
                }
                out.push(found);
            }
            at = info.ai_next;
        }
        libc::freeaddrinfo(list);
        Ok(out)
    }
}

fn to_ascii(host: &str) -> String {
    if host.is_ascii() { host.into() } else { idna::domain_to_ascii(host).unwrap_or_else(|_| host.into()) }
}

/// `new Resolver({ timeout, tries })` options.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResolverOptions {
    /// Milliseconds before a try is given up (doubled each round over the servers). 5000 by default.
    pub timeout: Option<i64>,
    /// Rounds over the servers. 4 by default.
    pub tries: Option<u32>,
}

/// An MX record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MxRecord {
    pub exchange: String,
    pub priority: u16,
}
/// An SRV record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SrvRecord {
    pub name: String,
    pub port: u16,
    pub priority: u16,
    pub weight: u16,
}

/// `dns.promises.Resolver`: asks the DNS servers itself, reads no hosts file, and can be cancelled.
/// Errors read `queryA ENOTFOUND host`, with codes `ENOTFOUND ENODATA ETIMEOUT ESERVFAIL ECONNREFUSED ECANCELLED EBADNAME …`.
#[derive(Clone)]
pub struct Resolver(Rc<Inner>);
struct Inner {
    timeout: u64,
    tries: u32,
    servers: RefCell<Vec<SocketAddr>>,
    cancelled: RefCell<Deferred<()>>,
}
impl Default for Resolver {
    fn default() -> Self {
        Self::new(ResolverOptions::default())
    }
}

const A: u16 = 1;
const NS: u16 = 2;
const CNAME: u16 = 5;
const PTR: u16 = 12;
const MX: u16 = 15;
const TXT: u16 = 16;
const AAAA: u16 = 28;
const SRV: u16 = 33;

impl Resolver {
    /// `new Resolver(options)`, with the servers of `/etc/resolv.conf` (`127.0.0.1` when it names none).
    pub fn new(options: ResolverOptions) -> Self {
        Self(Rc::new(Inner {
            timeout: options.timeout.filter(|t| *t > 0).unwrap_or(5000) as u64,
            tries: options.tries.unwrap_or(4).max(1),
            servers: RefCell::new(system_servers()),
            cancelled: RefCell::new(Deferred::new()),
        }))
    }
    /// `setServers(["1.1.1.1", "127.0.0.1:5353", "[::1]:53"])`; `ERR_INVALID_IP_ADDRESS` for anything else.
    pub fn set_servers<S: AsRef<str>>(&self, servers: &[S]) -> Result<()> {
        let parsed = servers.iter().map(|s| parse_server(s.as_ref())).collect::<Result<Vec<_>>>()?;
        *self.0.servers.borrow_mut() = parsed;
        Ok(())
    }
    /// `getServers()`: the port only when it is not 53.
    pub fn get_servers(&self) -> Vec<String> {
        self.0.servers.borrow().iter().map(|s| if s.port() == 53 { s.ip().to_string() } else { s.to_string() }).collect()
    }
    /// `cancel()`: every query in flight fails with `ECANCELLED`.
    pub fn cancel(&self) {
        let old = self.0.cancelled.replace(Deferred::new());
        old.resolve(());
    }
    /// `resolve4(host)`.
    pub async fn resolve4(&self, host: &str) -> Result<Vec<String>> {
        self.query(host, A, "queryA", |m, at, len| (len == 4).then(|| Ipv4Addr::new(m[at], m[at + 1], m[at + 2], m[at + 3]).to_string())).await
    }
    /// `resolve6(host)`.
    pub async fn resolve6(&self, host: &str) -> Result<Vec<String>> {
        self.query(host, AAAA, "queryAaaa", |m, at, _| Some(Ipv6Addr::from(<[u8; 16]>::try_from(m.get(at..at + 16)?).ok()?).to_string())).await
    }
    /// `resolveCname(host)`.
    pub async fn resolve_cname(&self, host: &str) -> Result<Vec<String>> {
        self.query(host, CNAME, "queryCname", |m, at, _| name_at(m, at).map(|n| n.0)).await
    }
    /// `resolveNs(host)`.
    pub async fn resolve_ns(&self, host: &str) -> Result<Vec<String>> {
        self.query(host, NS, "queryNs", |m, at, _| name_at(m, at).map(|n| n.0)).await
    }
    /// `resolvePtr(host)`.
    pub async fn resolve_ptr(&self, host: &str) -> Result<Vec<String>> {
        self.query(host, PTR, "queryPtr", |m, at, _| name_at(m, at).map(|n| n.0)).await
    }
    /// `resolveTxt(host)`: each record is its list of strings, one character per byte (latin1), as Node gives them.
    pub async fn resolve_txt(&self, host: &str) -> Result<Vec<Vec<String>>> {
        self.query(host, TXT, "queryTxt", |m, at, len| {
            let (mut at, end) = (at, at + len);
            let mut parts = vec![];
            while at < end {
                let n = *m.get(at)? as usize;
                parts.push(m.get(at + 1..at + 1 + n)?.iter().map(|b| *b as char).collect());
                at += 1 + n;
            }
            Some(parts)
        })
        .await
    }
    /// `resolveMx(host)`.
    pub async fn resolve_mx(&self, host: &str) -> Result<Vec<MxRecord>> {
        self.query(host, MX, "queryMx", |m, at, _| Some(MxRecord { priority: u16_at(m, at)?, exchange: name_at(m, at + 2)?.0 })).await
    }
    /// `resolveSrv(host)`.
    pub async fn resolve_srv(&self, host: &str) -> Result<Vec<SrvRecord>> {
        self.query(host, SRV, "querySrv", |m, at, _| Some(SrvRecord { priority: u16_at(m, at)?, weight: u16_at(m, at + 2)?, port: u16_at(m, at + 4)?, name: name_at(m, at + 6)?.0 })).await
    }
    /// `reverse(ip)`: its PTR names.
    pub async fn reverse(&self, ip: &str) -> Result<Vec<String>> {
        let name = match ip.parse::<IpAddr>() {
            Ok(IpAddr::V4(a)) => {
                let [a, b, c, d] = a.octets();
                format!("{d}.{c}.{b}.{a}.in-addr.arpa")
            }
            Ok(IpAddr::V6(a)) => a.octets().iter().rev().map(|b| format!("{:x}.{:x}.", b & 15, b >> 4)).collect::<String>() + "ip6.arpa",
            Err(_) => return Err(query_error("EINVAL", "getHostByAddr", ip)),
        };
        self.query(&name, PTR, "getHostByAddr", |m, at, _| name_at(m, at).map(|n| n.0)).await.map_err(|e| query_error(e.code().unwrap_or("EFORMERR"), "getHostByAddr", ip))
    }

    async fn query<T>(&self, host: &str, kind: u16, syscall: &str, read: impl Fn(&[u8], usize, usize) -> Option<T>) -> Result<Vec<T>> {
        let cancelled = self.0.cancelled.borrow().promise();
        let fail = |code: &str| query_error(code, syscall, host);
        let mut id = [0u8; 2];
        let packet = question(&to_ascii(host), kind).ok_or_else(|| fail("EBADNAME"))?;
        random(&mut id);
        let packet = [&id[..], &packet[2..]].concat();
        let message = tokio::select! {
            biased;
            _ = cancelled => return Err(fail("ECANCELLED")),
            m = self.ask(&packet) => m.map_err(fail)?,
        };
        let records = answers(&message, kind).ok_or_else(|| fail("EBADRESP"))?;
        let found: Vec<T> = records.into_iter().map(|(at, len)| read(&message, at, len)).collect::<Option<_>>().ok_or_else(|| fail("EBADRESP"))?;
        // An alias without an address is an answer: `resolve4` gives an empty list for it.
        let alias = || matches!(kind, A | AAAA) && answers(&message, CNAME).is_some_and(|a| !a.is_empty());
        if found.is_empty() && !alias() { Err(fail("ENODATA")) } else { Ok(found) }
    }

    /// The first usable reply, trying every server `tries` times.
    async fn ask(&self, packet: &[u8]) -> std::result::Result<Vec<u8>, &'static str> {
        let servers = self.0.servers.borrow().clone();
        let mut last = "ETIMEOUT";
        for round in 0..self.0.tries {
            for server in &servers {
                let wait = Duration::from_millis(self.0.timeout.saturating_mul(1 << round.min(16)));
                let reply = match tokio::time::timeout(wait, exchange(*server, packet)).await {
                    Ok(Ok(m)) => m,
                    Ok(Err(e)) => {
                        last = if e.kind() == io::ErrorKind::ConnectionRefused || e.kind() == io::ErrorKind::NetworkUnreachable || e.kind() == io::ErrorKind::HostUnreachable { "ECONNREFUSED" } else { "ETIMEOUT" };
                        continue;
                    }
                    Err(_) => {
                        last = "ETIMEOUT";
                        continue;
                    }
                };
                last = match reply[3] & 15 {
                    1 => return Err("EFORMERR"),
                    3 => return Err("ENOTFOUND"),
                    // The next server may do better.
                    2 => "ESERVFAIL",
                    4 => "ENOTIMP",
                    5 => "EREFUSED",
                    _ => return Ok(reply),
                };
            }
        }
        Err(last)
    }
}

fn query_error(code: &str, syscall: &str, host: &str) -> Error {
    let name = if host.is_empty() { String::new() } else { format!(" {host}") };
    let e = Error::new(format!("{syscall} {code}{name}")).with_code(code).with_prop("syscall", syscall);
    if host.is_empty() { e } else { e.with_prop("hostname", host) }
}

async fn exchange(server: SocketAddr, packet: &[u8]) -> io::Result<Vec<u8>> {
    let local: SocketAddr = if server.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
    let socket = tokio::net::UdpSocket::bind(local).await?;
    socket.connect(server).await?;
    socket.send(packet).await?;
    let mut buffer = vec![0u8; 65535];
    let reply = loop {
        let n = socket.recv(&mut buffer).await?;
        if is_reply(&buffer[..n], packet) {
            break buffer[..n].to_vec();
        }
    };
    if reply[2] & 2 == 0 {
        return Ok(reply);
    }
    // Truncated: ask again over TCP.
    let mut tcp = tokio::net::TcpStream::connect(server).await?;
    tcp.write_all(&[&(packet.len() as u16).to_be_bytes()[..], packet].concat()).await?;
    let len = tcp.read_u16().await? as usize;
    let mut reply = vec![0u8; len];
    tcp.read_exact(&mut reply).await?;
    if is_reply(&reply, packet) { Ok(reply) } else { Err(io::Error::from(io::ErrorKind::InvalidData)) }
}
/// A response to this very question.
fn is_reply(m: &[u8], asked: &[u8]) -> bool {
    m.len() >= 12 && m[..2] == asked[..2] && m[2] & 0x80 != 0 && (u16_at(m, 4) == Some(0) || (name_at(m, 12).map(|(n, _)| n.to_lowercase()) == name_at(asked, 12).map(|(n, _)| n.to_lowercase())))
}

/// A recursive query with id 0, or `None` for a name DNS cannot carry.
fn question(host: &str, kind: u16) -> Option<Vec<u8>> {
    let mut m = vec![0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    let host = host.strip_suffix('.').unwrap_or(host);
    if !host.is_empty() {
        for label in host.split('.') {
            // The characters c-ares lets through in a host name.
            let known = |b: u8| b.is_ascii_alphanumeric() || b"-_/*".contains(&b);
            if label.is_empty() || label.len() > 63 || !label.bytes().all(known) {
                return None;
            }
            m.push(label.len() as u8);
            m.extend_from_slice(label.as_bytes());
        }
    }
    m.push(0);
    if m.len() - 12 > 255 {
        return None;
    }
    m.extend_from_slice(&kind.to_be_bytes());
    m.extend_from_slice(&[0, 1]);
    Some(m)
}
fn u16_at(m: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*m.get(at)?, *m.get(at + 1)?]))
}
/// The name at `at`, and where what follows it starts.
fn name_at(m: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = vec![];
    let mut next = None;
    for _ in 0..128 {
        let n = *m.get(at)? as usize;
        if n == 0 {
            return Some((labels.join("."), next.unwrap_or(at + 1)));
        }
        if n & 0xc0 == 0xc0 {
            next = next.or(Some(at + 2));
            at = (n & 0x3f) << 8 | *m.get(at + 1)? as usize;
        } else {
            labels.push(String::from_utf8_lossy(m.get(at + 1..at + 1 + n)?).into_owned());
            at += 1 + n;
        }
    }
    None
}
/// Where the data of each answer of type `kind` lies.
fn answers(m: &[u8], kind: u16) -> Option<Vec<(usize, usize)>> {
    let mut at = 12;
    for _ in 0..u16_at(m, 4)? {
        at = name_at(m, at)?.1 + 4;
    }
    let mut out = vec![];
    for _ in 0..u16_at(m, 6)? {
        let start = name_at(m, at)?.1;
        let len = u16_at(m, start + 8)? as usize;
        m.get(start + 10..start + 10 + len)?;
        if u16_at(m, start)? == kind {
            out.push((start + 10, len));
        }
        at = start + 10 + len;
    }
    Some(out)
}
fn random(buf: &mut [u8]) {
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| io::Read::read_exact(&mut f, buf));
    if ok.is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        buf.iter_mut().zip(n.to_le_bytes()).for_each(|(b, r)| *b = r);
    }
}
fn system_servers() -> Vec<SocketAddr> {
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let found: Vec<SocketAddr> = conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|l| l.split_whitespace().next())
        .filter_map(|s| s.split('%').next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .collect();
    if found.is_empty() { vec![(Ipv4Addr::LOCALHOST, 53).into()] } else { found }
}
fn parse_server(s: &str) -> Result<SocketAddr> {
    let invalid = || coded("TypeError", "ERR_INVALID_IP_ADDRESS", format!("Invalid IP address: {s}"));
    let ip = |t: &str| t.split('%').next().and_then(|t| t.parse::<IpAddr>().ok());
    if is_ip(s) != 0 {
        return Ok(SocketAddr::new(ip(s).ok_or_else(invalid)?, 53));
    }
    let (host, port) = if let Some((host, rest)) = s.strip_prefix('[').and_then(|r| r.split_once(']')) {
        if is_ip(host) == 0 {
            return Err(invalid());
        }
        (host, rest.strip_prefix(':').filter(|p| p.bytes().all(|b| b.is_ascii_digit())).unwrap_or(""))
    } else {
        let (host, port) = s.rsplit_once(':').ok_or_else(invalid)?;
        if !is_ipv4(host) || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        (host, port)
    };
    let port = match port.parse::<u64>() {
        Ok(0) | Err(_) => 53,
        Ok(p) => u16::try_from(p).map_err(|_| crate::net::bad_port(p as i64))?,
    };
    Ok(SocketAddr::new(ip(host).ok_or_else(invalid)?, port))
}
