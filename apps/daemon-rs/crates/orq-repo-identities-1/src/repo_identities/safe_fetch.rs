//! Port of apps/daemon/src/repo-identities/safe-fetch.ts
//!
//! An SSRF guard for fetching from user-named websites (spec 2026-10-18 §3b).
//!
//! Every request hop resolves its host once, refuses it when ANY answer is a non-public address, and pins the TCP connection to the
//! vetted answers (an undici `Agent` whose connect `lookup` returns them), so a second DNS answer can't swap in a private address. TLS
//! still verifies the real hostname. Redirects are followed by hand, each hop re-validated the same way.
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::dns::{LookupAddress, LookupFunction};
use rt::json::{Map, Value};
use rt::url::Url;
use rt::{ErrorClass, LocalBoxFuture, Result};
use std::borrow::Cow;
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

/// GET `url` behind the guard, following at most `max_redirects` redirects by hand. Every error is a [`SafeFetchError`]. A non-2xx final
/// status is returned (with an empty body), not an error.
pub async fn guarded_get(url: &str, options: &GuardedGetOptions) -> Result<GuardedResponse> {
    todo!()
}

/// The URL as a request target: the required scheme (https, or http with an `unsafe_test_server`), no credentials, no port, a hostname
/// that passes [`hostname_problem`]; its fragment is dropped. Every error is a [`SafeFetchError`].
pub fn check_request_url(input: &str, unsafe_test_server: Option<UnsafeTestServer>) -> Result<Url> {
    todo!()
}

/// The address inside an IP-literal URL hostname (`1.2.3.4`, `[::1]`), or `None` for a name.
pub fn ip_literal(hostname: &str) -> Option<&str> {
    todo!()
}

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
    todo!()
}

/// A `net.connect` lookup that answers only `hostname`, and only with the already-vetted `addresses`: the socket never asks DNS again.
/// Anything else fails with `ENOTFOUND`.
pub fn pinned_lookup(hostname: &str, addresses: Vec<LookupAddress>) -> LookupFunction {
    todo!()
}

/// True when `ip` is anything but a public unicast address: loopback, unspecified, private, link-local, CGNAT, ULA, multicast, reserved,
/// benchmarking, documentation, metadata, and the IPv4-mapped/compatible/translated, NAT64 and 6to4 forms of blocked IPv4 addresses.
/// IPv6 outside global unicast `2000::/3` is refused outright. Anything unparsable counts as blocked.
pub fn is_blocked_address(ip: &str) -> bool {
    todo!()
}
