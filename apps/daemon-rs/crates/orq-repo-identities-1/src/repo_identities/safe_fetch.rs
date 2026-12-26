//! Port of apps/daemon/src/repo-identities/safe-fetch.ts
//!
//! An SSRF guard for fetching from user-named websites (spec 2026-10-18 §3b).
//!
//! Every request hop resolves its host once, refuses it when ANY answer is a non-public address, and pins the TCP connection to the
//! vetted answers (an undici `Agent` whose connect `lookup` returns them), so a second DNS answer can't swap in a private address. TLS
//! still verifies the real hostname. Redirects are followed by hand, each hop re-validated the same way.
use futures::future::{Either, select};
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::dns::{LookupAddress, LookupFunction};
use rt::http::HttpHeaders;
use rt::json::{Map, Value};
use rt::net::{is_ipv4, is_ipv6};
use rt::undici::{Agent, AgentOptions, Connect, ConnectTarget, ConnectorOptions, RequestOptions, build_connector, request};
use rt::url::Url;
use rt::{Error, ErrorClass, LocalBoxFuture, Result, re, str16};
use std::borrow::Cow;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::pin::pin;
use std::rc::Rc;

rt::string_enum! {
    /// [`SafeFetchError::kind`].
    pub enum SafeFetchErrorKind {
        /// The URL itself is unusable: wrong scheme, a port, credentials, a public IP literal.
        InvalidUrl = "invalid-url",
        /// The host is (or resolves to, or redirects to) a non-public address or a local-only name.
        Blocked = "blocked",
        TooManyRedirects = "too-many-redirects",
        /// DNS, connect, TLS or HTTP protocol failure.
        Network = "network",
        /// The caller's signal (the overall deadline) fired.
        Aborted = "aborted",
        /// The body ran past `max_bytes` with [`Overflow::Reject`].
        TooLarge = "too-large",
    }
}

/// Its message is for logs only and never holds a response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeFetchError {
    pub kind: SafeFetchErrorKind,
    pub message: String,
}
impl SafeFetchError {
    pub fn new(kind: SafeFetchErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}
impl ErrorClass for SafeFetchError {
    fn name(&self) -> Cow<'static, str> {
        "SafeFetchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("kind".to_owned(), self.kind.as_str().into())])
    }
}

/// Resolves a hostname to every address it has (like `dns.lookup(host, { all: true })`).
pub type LookupAll = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Vec<LookupAddress>>>>;

/// The system's resolver, answers in its own order.
pub fn default_lookup_all() -> LookupAll {
    Rc::new(|hostname| Box::pin(async move { rt::dns::lookup_all(&hostname).await }))
}

rt::string_enum! {
    /// What a body over [`GuardedGetOptions::max_bytes`] does.
    pub enum Overflow {
        /// Keep the first `max_bytes` and stop reading.
        Truncate = "truncate",
        /// Fail with [`SafeFetchErrorKind::TooLarge`].
        Reject = "reject",
    }
}

/// See [`GuardedGetOptions::unsafe_test_server`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsafeTestServer {
    pub port: u16,
}

/// How [`guarded_get`] fetches.
#[derive(Clone)]
pub struct GuardedGetOptions {
    /// The overall deadline; also aborts DNS waits and body reads.
    pub signal: AbortSignal,
    /// Body cap in bytes.
    pub max_bytes: usize,
    pub overflow: Overflow,
    pub max_redirects: i64,
    pub headers: IndexMap<String, String>,
    /// [`default_lookup_all`] when `None`.
    pub lookup: Option<LookupAll>,
    /// TEST ONLY, never set by the routes. Speak plain HTTP instead of HTTPS and connect every vetted request to `127.0.0.1:port`, so
    /// tests can serve fake hostnames from a local server while DNS vetting, redirects and caps run exactly as in production.
    pub unsafe_test_server: Option<UnsafeTestServer>,
}

/// What [`guarded_get`] got.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardedResponse {
    /// The URL that answered, after redirects.
    pub url: Url,
    pub status: u16,
    /// Lowercased names; the first value of repeated headers.
    pub headers: IndexMap<String, String>,
    /// Empty unless the status is 2xx.
    pub body: Vec<u8>,
    /// True when [`Overflow::Truncate`] cut the body at `max_bytes`.
    pub truncated: bool,
}

fn failed<T>(kind: SafeFetchErrorKind, message: impl Into<String>) -> Result<T> {
    Err(SafeFetchError::new(kind, message).into())
}

const REDIRECT_STATUSES: &[u16] = &[301, 302, 303, 307, 308];

/// GET `url` behind the guard, following at most `max_redirects` redirects by hand. Every error is a [`SafeFetchError`]. A non-2xx final
/// status is returned (with an empty body), not an error.
pub async fn guarded_get(url: &str, options: &GuardedGetOptions) -> Result<GuardedResponse> {
    let mut current = check_request_url(url, options.unsafe_test_server)?;
    let mut redirects = 0;
    loop {
        let location = match guarded_hop(&current, options).await? {
            Hop::Answer(response) => return Ok(response),
            Hop::Redirect(location) => location,
        };
        if redirects >= options.max_redirects {
            return failed(SafeFetchErrorKind::TooManyRedirects, format!("More than {} redirects from {url}", options.max_redirects));
        }
        let Ok(next) = current.join(&location) else {
            return failed(SafeFetchErrorKind::InvalidUrl, "A redirect pointed to an unparsable URL");
        };
        current = check_request_url(next.href(), options.unsafe_test_server)?;
        redirects += 1;
    }
}

/// The URL as a request target: the required scheme (https, or http with an `unsafe_test_server`), no credentials, no port, a hostname
/// that passes [`hostname_problem`]; its fragment is dropped. Every error is a [`SafeFetchError`].
pub fn check_request_url(input: &str, unsafe_test_server: Option<UnsafeTestServer>) -> Result<Url> {
    use SafeFetchErrorKind::{Blocked, InvalidUrl};
    let Ok(mut url) = Url::parse(input) else {
        return failed(InvalidUrl, "Unparsable URL");
    };
    let scheme = if unsafe_test_server.is_some() { "http:" } else { "https:" };
    if url.protocol() != scheme {
        return failed(InvalidUrl, format!("Only {scheme} URLs are fetched"));
    }
    if !url.username().is_empty() || !url.password().is_empty() {
        return failed(InvalidUrl, "URLs with credentials are not fetched");
    }
    if !url.port().is_empty() {
        return failed(InvalidUrl, "URLs with a port are not fetched");
    }
    if let Some(literal) = ip_literal(url.hostname()) {
        return failed(if is_blocked_address(literal) { Blocked } else { InvalidUrl }, "IP-literal hosts are not fetched");
    }
    if let Some(problem) = hostname_problem(url.hostname().strip_suffix('.').unwrap_or(url.hostname())) {
        let kind = if problem == HostnameProblem::Local { Blocked } else { InvalidUrl };
        return failed(kind, format!("Host refused ({})", problem.as_str()));
    }
    url.set_hash("");
    Ok(url)
}

/// The address inside an IP-literal URL hostname (`1.2.3.4`, `[::1]`), or `None` for a name.
pub fn ip_literal(hostname: &str) -> Option<&str> {
    if is_ipv4(hostname) {
        return Some(hostname);
    }
    if let Some(inside) = hostname.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        return Some(inside);
    }
    is_ipv6(hostname).then_some(hostname)
}

const LOCAL_SUFFIXES: &[&str] = &[".localhost", ".local", ".internal", ".home.arpa"];
const METADATA_HOSTS: &[&str] = &["metadata.google.internal", "metadata.goog", "metadata.tencentyun.com"];

rt::string_enum! {
    /// Why [`hostname_problem`] refuses a name.
    pub enum HostnameProblem {
        /// It only means something on this host or network.
        Local = "local",
        /// Not a plausible DNS name.
        Malformed = "malformed",
    }
}

/// Why a lowercased, punycoded hostname (no trailing dot) may not be fetched, or `None` when it may: `Local` for names that only mean
/// something on this host or network (localhost, `.local`, `.internal`, single labels that resolve through search domains, metadata
/// hosts) and `Malformed` for anything that is not a plausible DNS name.
pub fn hostname_problem(hostname: &str) -> Option<HostnameProblem> {
    if hostname.is_empty() || str16::len(hostname) > 253 {
        return Some(HostnameProblem::Malformed);
    }
    if hostname == "localhost" || METADATA_HOSTS.contains(&hostname) {
        return Some(HostnameProblem::Local);
    }
    if LOCAL_SUFFIXES.iter().any(|suffix| hostname.ends_with(suffix)) {
        return Some(HostnameProblem::Local);
    }
    if !hostname.contains('.') {
        return Some(HostnameProblem::Local);
    }
    let label = re!(r"^[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9_])?$");
    if !hostname.split('.').all(|part| label.test(part)) {
        return Some(HostnameProblem::Malformed);
    }
    None
}

// One hop

enum Hop {
    Answer(GuardedResponse),
    /// A `location` to follow.
    Redirect(String),
}

async fn guarded_hop(url: &Url, options: &GuardedGetOptions) -> Result<Hop> {
    if options.signal.aborted() {
        return failed(SafeFetchErrorKind::Aborted, "Deadline passed");
    }
    let lookup_all = options.lookup.clone().unwrap_or_else(default_lookup_all);
    let addresses = vet_host(url.hostname(), &lookup_all, &options.signal).await?;

    let connect = match options.unsafe_test_server {
        Some(server) => {
            let here = LookupAddress { address: "127.0.0.1".to_owned(), family: 4 };
            let lookup = Some(pinned_lookup(url.hostname(), vec![here]));
            let connector = build_connector(ConnectorOptions { lookup, ..Default::default() });
            Connect::with(move |to, callback| connector(ConnectTarget { port: server.port.to_string(), ..to }, callback))
        }
        None => ConnectorOptions { lookup: Some(pinned_lookup(url.hostname(), addresses)), ..Default::default() }.into(),
    };
    let agent = Agent::new(AgentOptions { connect, connections: Some(1), ..Default::default() });
    let answer = ask(url, options, &agent).await;
    let _ = agent.destroy().await;
    answer
}

/// The request of a vetted hop, over its own `agent`.
async fn ask(url: &Url, options: &GuardedGetOptions, agent: &Agent) -> Result<Hop> {
    let GuardedGetOptions { signal, max_bytes, overflow, .. } = options;
    let too_large = || SafeFetchError::new(SafeFetchErrorKind::TooLarge, format!("Body of {} over {max_bytes} bytes", url.host()));
    let mut asked = options.headers.clone();
    asked.insert("accept-encoding".to_owned(), "identity".to_owned());
    let sent = request(
        url,
        RequestOptions {
            dispatcher: Some(agent.into()),
            method: Some("GET".to_owned()),
            headers: HttpHeaders::from_iter(asked).into(),
            signal: Some(signal.clone()),
            ..Default::default()
        },
    );
    let Ok(response) = sent.await else {
        if signal.aborted() {
            return failed(SafeFetchErrorKind::Aborted, "Deadline passed");
        }
        return failed(SafeFetchErrorKind::Network, format!("Request to {} failed", url.host()));
    };

    let headers = flatten_headers(&response.headers);
    let (status, body) = (response.status_code, response.body);
    // Destroying an undici body emits an AbortError; it is expected whenever we stop reading.
    body.on_error(|_| {});
    if REDIRECT_STATUSES.contains(&status)
        && let Some(location) = headers.get("location").filter(|location| !location.is_empty())
    {
        body.destroy();
        return Ok(Hop::Redirect(location.clone()));
    }
    if !(200..=299).contains(&status) {
        body.destroy();
        return Ok(Hop::Answer(GuardedResponse { url: url.clone(), status, headers, body: Vec::new(), truncated: false }));
    }

    let declared = headers.get("content-length").map_or(f64::NAN, |length| rt::num::number(length));
    if *overflow == Overflow::Reject && declared.is_finite() && declared > *max_bytes as f64 {
        body.destroy();
        return Err(too_large().into());
    }

    let mut read: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut chunks = body.iter();
    while let Some(chunk) = chunks.next().await {
        let Ok(chunk) = chunk else {
            if signal.aborted() {
                return failed(SafeFetchErrorKind::Aborted, "Deadline passed");
            }
            return failed(SafeFetchErrorKind::Network, format!("Reading from {} failed", url.host()));
        };
        if read.len() + chunk.len() > *max_bytes {
            body.destroy();
            if *overflow == Overflow::Reject {
                return Err(too_large().into());
            }
            read.extend_from_slice(&chunk[..max_bytes - read.len()]);
            truncated = true;
            break;
        }
        read.extend_from_slice(&chunk);
    }
    Ok(Hop::Answer(GuardedResponse { url: url.clone(), status, headers, body: read, truncated }))
}

/// Resolve once and refuse the host if any answer is not a public address.
async fn vet_host(hostname: &str, lookup: &LookupAll, signal: &AbortSignal) -> Result<Vec<LookupAddress>> {
    let Ok(addresses) = until_aborted(lookup(hostname.to_owned()), signal).await else {
        if signal.aborted() {
            return failed(SafeFetchErrorKind::Aborted, "Deadline passed");
        }
        return failed(SafeFetchErrorKind::Network, format!("DNS lookup of {hostname} failed"));
    };
    if addresses.is_empty() {
        return failed(SafeFetchErrorKind::Network, format!("DNS lookup of {hostname} found nothing"));
    }
    if addresses.iter().any(|entry| is_blocked_address(&entry.address)) {
        return failed(SafeFetchErrorKind::Blocked, format!("{hostname} resolves to a non-public address"));
    }
    Ok(addresses)
}

/// The brackets of an IPv6 hostname taken off (either one, as TS's `/^\[|\]$/g`).
fn without_brackets(hostname: &str) -> &str {
    let hostname = hostname.strip_prefix('[').unwrap_or(hostname);
    hostname.strip_suffix(']').unwrap_or(hostname)
}

/// A `net.connect` lookup that answers only `hostname`, and only with the already-vetted `addresses`: the socket never asks DNS again.
/// Anything else fails with `ENOTFOUND`.
pub fn pinned_lookup(hostname: &str, addresses: Vec<LookupAddress>) -> LookupFunction {
    let expected = without_brackets(hostname).to_lowercase();
    Rc::new(move |requested, options| {
        let refused = |message: String| Err(Error::new(message).with_code("ENOTFOUND"));
        let answer = if without_brackets(&requested).to_lowercase() != expected || addresses.is_empty() {
            refused(format!("Refusing to resolve {requested}"))
        } else {
            let family = if matches!(options.family, 4 | 6) { options.family } else { 0 };
            let matching: Vec<_> = addresses.iter().filter(|entry| family == 0 || entry.family == family).cloned().collect();
            if matching.is_empty() { refused(format!("No IPv{family} address for {requested}")) } else { Ok(matching) }
        };
        Box::pin(async move { answer })
    })
}

/// `promise`'s outcome, or an `Aborted` error as soon as `signal` fires (`promise` then goes on unheard).
async fn until_aborted<T: Clone + 'static>(promise: LocalBoxFuture<'static, Result<T>>, signal: &AbortSignal) -> Result<T> {
    let running = rt::spawn(promise);
    if signal.aborted() {
        return failed(SafeFetchErrorKind::Aborted, "Deadline passed");
    }
    match select(pin!(signal.wait()), running).await {
        Either::Left(_) => failed(SafeFetchErrorKind::Aborted, "Deadline passed"),
        Either::Right((outcome, _)) => outcome,
    }
}

fn flatten_headers(raw: &HttpHeaders) -> IndexMap<String, String> {
    raw.iter().filter_map(|(name, value)| Some((name.to_lowercase(), value.first()?.to_owned()))).collect()
}

// Address classification

/// (network, prefix length) over the 32-bit address.
const BLOCKED_V4: &[([u8; 4], u32)] = &[
    ([0, 0, 0, 0], 8),       // "this network", unspecified
    ([10, 0, 0, 0], 8),      // private
    ([100, 64, 0, 0], 10),   // CGNAT (incl. 100.100.100.200, Alibaba metadata)
    ([127, 0, 0, 0], 8),     // loopback
    ([169, 254, 0, 0], 16),  // link-local (incl. 169.254.169.254 metadata)
    ([172, 16, 0, 0], 12),   // private
    ([192, 0, 0, 0], 24),    // IETF protocol assignments
    ([192, 0, 2, 0], 24),    // TEST-NET-1
    ([192, 88, 99, 0], 24),  // 6to4 relay anycast
    ([192, 168, 0, 0], 16),  // private
    ([198, 18, 0, 0], 15),   // benchmarking
    ([198, 51, 100, 0], 24), // TEST-NET-2
    ([203, 0, 113, 0], 24),  // TEST-NET-3
    ([224, 0, 0, 0], 4),     // multicast
    ([240, 0, 0, 0], 4),     // reserved, incl. 255.255.255.255 broadcast
];

/// Explicitly named cloud metadata addresses (each is also inside a blocked range).
const METADATA_ADDRESSES: &[&str] = &["169.254.169.254", "169.254.170.2", "100.100.100.200", "fd00:ec2::254"];

/// True when `ip` is anything but a public unicast address: loopback, unspecified, private, link-local, CGNAT, ULA, multicast, reserved,
/// benchmarking, documentation, metadata, and the IPv4-mapped/compatible/translated, NAT64 and 6to4 forms of blocked IPv4 addresses.
/// IPv6 outside global unicast `2000::/3` is refused outright. Anything unparsable counts as blocked.
pub fn is_blocked_address(ip: &str) -> bool {
    let address = re!(r"%.*$").replace(without_brackets(str16::trim(ip)), "").to_lowercase();
    if METADATA_ADDRESSES.contains(&address.as_str()) {
        return true;
    }
    if let Ok(v4) = address.parse::<Ipv4Addr>() {
        return is_blocked_v4(v4.octets());
    }
    if let Ok(v6) = address.parse::<Ipv6Addr>() {
        return is_blocked_v6(v6.octets());
    }
    true
}

fn is_blocked_v4(octets: [u8; 4]) -> bool {
    let value = u32::from_be_bytes(octets);
    BLOCKED_V4.iter().any(|(network, prefix)| value & (u32::MAX << (32 - prefix)) == u32::from_be_bytes(*network))
}

fn is_blocked_v6(b: [u8; 16]) -> bool {
    let zeros = |from: usize, to: usize| b[from..to].iter().all(|byte| *byte == 0);
    let tail_v4 = || is_blocked_v4([b[12], b[13], b[14], b[15]]);

    // ::/96: unspecified, loopback and the deprecated IPv4-compatible form, never a website.
    if zeros(0, 12) {
        return true;
    }
    // ::ffff:a.b.c.d: IPv4-mapped.
    if zeros(0, 10) && b[10] == 0xff && b[11] == 0xff {
        return tail_v4();
    }
    // ::ffff:0:a.b.c.d: IPv4-translated (SIIT).
    if zeros(0, 8) && b[8] == 0xff && b[9] == 0xff && b[10] == 0 && b[11] == 0 {
        return tail_v4();
    }
    let nat64 = b[..4] == [0x00, 0x64, 0xff, 0x9b];
    // 64:ff9b::/96: NAT64 well-known prefix.
    if nat64 && zeros(4, 12) {
        return tail_v4();
    }
    // 64:ff9b:1::/48: local-use NAT64.
    if nat64 && b[4] == 0x00 && b[5] == 0x01 {
        return true;
    }
    // 2002::/16: 6to4, the IPv4 address in bytes 2..5.
    if b[0] == 0x20 && b[1] == 0x02 {
        return is_blocked_v4([b[2], b[3], b[4], b[5]]);
    }

    // Everything else must be global unicast 2000::/3 (this excludes fc00::/7 ULA, fe80::/10 link-local, fec0::/10 site-local, ff00::/8
    // multicast, 100::/64 discard and the rest).
    if b[0] & 0xe0 != 0x20 {
        return true;
    }
    // 2001::/23: IETF protocol assignments (Teredo, benchmarking 2001:2::/48, ORCHID).
    if b[0] == 0x20 && b[1] == 0x01 && b[2] & 0xfe == 0x00 {
        return true;
    }
    // 2001:db8::/32: documentation.
    if b[..4] == [0x20, 0x01, 0x0d, 0xb8] {
        return true;
    }
    // 3fff::/20: documentation.
    b[0] == 0x3f && b[1] == 0xff && b[2] & 0xf0 == 0x00
}

#[cfg(test)]
#[path = "safe_fetch_test.rs"]
mod safe_fetch_test;
