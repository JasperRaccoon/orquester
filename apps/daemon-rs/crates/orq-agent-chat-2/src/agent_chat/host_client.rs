//! Port of apps/daemon/src/agent-chat/host-client.ts
//!
//! The daemon's HTTP client for the agent host's unix socket (spec §3.1, §6).
//!
//! Every chat route is a proxy hop: the daemon authenticates the browser and then re-issues the request over
//! `<appdir>/daemon/agent-host.sock` with the 0600 shared token. Nothing here is ever reachable from a browser.
//!
//! Two shapes, because the surface has two: `json()` for a bounded request/response (commands, reads, health) and `open()` for the
//! long-lived NDJSON streams of §6.3, which must be piped with backpressure and cancelled the moment the client disconnects.
use super::host_directory::HostDirectory;
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::stream::{Bytes, Readable};
use rt::{Error, ErrorClass};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::borrow::Cow;
use std::rc::Rc;

/// Bounded request/response calls never hang a route. Streams opt out.
const HOST_REQUEST_TIMEOUT_MS: i64 = 20_000;

/// Ceiling on a buffered (`json()`) host response. Generous (a whole thread snapshot is a legitimate multi-megabyte read) but
/// finite, because the body is concatenated in daemon memory and nothing else bounds it.
const HOST_RESPONSE_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// A misroute is a small error envelope; a 409 body past this is not one, and is not buffered.
const MISROUTE_BODY_LIMIT_BYTES: usize = 64 * 1024;

/// The host is not answering: no socket, connection refused, or the request timed out. Every route maps this to 503
/// `HOST_UNAVAILABLE` (§6.2), the one error the client is told to retry with the same `commandId`.
///
/// `cause` is the failure it wraps, kept whole. That includes a request body that failed, and one such failure is the CALLER's
/// rather than the host's: a chat upload passing the daemon's cap must still answer 413, which is why `is_upload_too_large`
/// (`upload_stream.rs`) looks here too.
#[derive(Clone, Debug)]
pub struct HostUnavailableError {
    pub message: String,
    pub cause: Option<Error>,
}
impl HostUnavailableError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), cause: None }
    }
    /// `new HostUnavailableError(message, cause)`.
    pub fn with_cause(message: impl Into<String>, cause: Error) -> Self {
        Self { message: message.into(), cause: Some(cause) }
    }
}
impl ErrorClass for HostUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "HostUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some("HOST_UNAVAILABLE".into())
    }
    fn cause(&self) -> Option<Error> {
        self.cause.clone()
    }
}

/// An answer whose headers are in. The caller owns `body` and MUST either consume it or call [`HostStream::abort`].
#[derive(Clone)]
pub struct HostStream {
    pub status: i64,
    pub body: Readable,
    /// Tears the upstream down (client disconnect, backpressure overflow).
    pub abort: Rc<dyn Fn()>,
}
impl HostStream {
    /// `stream.abort()`.
    pub fn abort(&self) {
        (self.abort)()
    }
}

/// A bounded call's answer. `T` is what the caller casts the body to, as TS's `json<T>` does.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostJsonResponse<T = Value> {
    pub status: i64,
    /// Parsed body, or `None` when the body was empty or not JSON.
    pub value: Option<T>,
    pub raw: String,
}
impl HostJsonResponse<Value> {
    /// `json<T>()`: the body read as a `T`; a body that does not read as one is `None` (`raw` and `value` still tell it apart on
    /// the original).
    pub fn cast<T: DeserializeOwned>(self) -> HostJsonResponse<T> {
        HostJsonResponse { status: self.status, value: self.value.and_then(|value| serde_json::from_value(value).ok()), raw: self.raw }
    }
}

/// [`HostOpenInit::body`].
#[derive(Clone)]
pub enum HostBody {
    Text(String),
    Bytes(Bytes),
    /// Never retried on another host: it cannot be replayed.
    Stream(Readable),
}
impl From<String> for HostBody {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}
impl From<&str> for HostBody {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}
impl From<Bytes> for HostBody {
    fn from(bytes: Bytes) -> Self {
        Self::Bytes(bytes)
    }
}
impl From<Readable> for HostBody {
    fn from(stream: Readable) -> Self {
        Self::Stream(stream)
    }
}

/// The options of [`HostClient::open`].
#[derive(Clone, Default)]
pub struct HostOpenInit {
    pub body: Option<HostBody>,
    /// Laid over `host` and the bearer.
    pub headers: IndexMap<String, String>,
    /// Bounds the wait for the *headers*, never the body. `None`: 20 s; `Some(0)`: no bound.
    pub timeout_ms: Option<i64>,
    /// Aborts the upstream when it fires (client disconnect).
    pub signal: Option<AbortSignal>,
}

/// The options of [`HostClient::json`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostJsonInit {
    /// `None`: 20 s.
    pub timeout_ms: Option<i64>,
}
impl HostJsonInit {
    /// `{ timeoutMs }`.
    pub fn timeout(ms: i64) -> Self {
        Self { timeout_ms: Some(ms) }
    }
}

/// What every caller of "the agent host" depends on, as `Rc<dyn HostClient>`: one socket's [`AgentHostClient`], or the
/// [`RoutingHostClient`] that picks the host per request during an update (spec 2026-11-01 P2.4 R24). A caller cannot tell them
/// apart, and must not need to. Both fail with [`HostUnavailableError`] only. A request already sent finishes on the host even
/// when the returned future is dropped; `rt::spawn` a call nothing awaits.
#[async_trait(?Send)]
pub trait HostClient {
    /// Open a request and resolve once the response headers are in. `path` carries its query, encoded.
    async fn open(&self, method: &str, path: &str, init: HostOpenInit) -> rt::Result<HostStream>;
    /// A bounded JSON call. The body is read to completion; `value` is `None` when it is not JSON. `body: None` sends none.
    async fn json(&self, method: &str, path: &str, body: Option<Value>, init: HostJsonInit) -> rt::Result<HostJsonResponse>;
}

/// What an [`AgentHostClient`] talks to.
#[derive(Clone)]
pub struct AgentHostClientOptions {
    pub socket_path: String,
    /// Read at call time: the token is regenerated whenever a host is spawned.
    pub token: Rc<dyn Fn() -> Option<String>>,
}

/// One host's socket and token, no routing: a [`HostEndpoint`](super::host_directory::HostEndpoint)'s client.
pub struct AgentHostClient {
    opts: AgentHostClientOptions,
}
impl AgentHostClient {
    pub fn new(opts: AgentHostClientOptions) -> Self {
        Self { opts }
    }
}
#[async_trait(?Send)]
impl HostClient for AgentHostClient {
    /// `timeout_ms` bounds the *headers*, never the body: a §6.3 stream is deliberately long-lived, and a socket timeout on it
    /// would cut a healthy subscription every N seconds.
    async fn open(&self, method: &str, path: &str, init: HostOpenInit) -> rt::Result<HostStream> {
        todo!()
    }
    async fn json(&self, method: &str, path: &str, body: Option<Value>, init: HostJsonInit) -> rt::Result<HostJsonResponse> {
        todo!()
    }
}

/// "The agent host" while an update may have several (spec 2026-11-01 P2.4 R24), behind the same [`HostClient`] surface as one
/// socket's client, so no caller changes:
///
/// - A thread-scoped path (`/threads/:id…`, the id decoded) goes to [`HostDirectory::host_for_thread`]: the retiring host that
///   owns it, else the primary, once any adoption of it is done. Every other path goes to the primary.
/// - No host to send to is [`HostUnavailableError`]: callers answer 503, as during a restart.
/// - A 409 `THREAD_NOT_OWNED` calls [`HostDirectory::ownership_stale`] (which awaits the adoption that answer implies) and retries
///   ONCE on the host then resolved. A 409 `HOST_RETIRING` (create, fork) retries once on the primary. A second misroute is
///   [`HostUnavailableError`]: never a loop, and neither code ever reaches a client. A `THREAD_NOT_OWNED` whose `detail.threadId`
///   names another thread than the path's is about that other thread: [`HostUnavailableError`] at once, no retry, no ownership
///   marked stale.
/// - `open()` follows the same rules: the 409 arrives in the headers, before the caller reads.
///
/// **A streamed request body ([`HostBody::Stream`]: chat uploads) is never retried.** It cannot be replayed without buffering it.
/// Its owner is resolved first like any request, so the only misroute left is a release racing the upload: that answers 503 and
/// marks ownership stale, so the client's retry routes right.
///
/// Health, stop, retire and adopt address one generation, so they use that host's own endpoint client, never this.
pub struct RoutingHostClient {
    directory: Rc<dyn HostDirectory>,
}
impl RoutingHostClient {
    pub fn new(directory: Rc<dyn HostDirectory>) -> Self {
        Self { directory }
    }
}
#[async_trait(?Send)]
impl HostClient for RoutingHostClient {
    async fn open(&self, method: &str, path: &str, init: HostOpenInit) -> rt::Result<HostStream> {
        todo!()
    }
    async fn json(&self, method: &str, path: &str, body: Option<Value>, init: HostJsonInit) -> rt::Result<HostJsonResponse> {
        todo!()
    }
}
