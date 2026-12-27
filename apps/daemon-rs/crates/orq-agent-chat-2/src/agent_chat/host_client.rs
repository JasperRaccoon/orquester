//! Port of apps/daemon/src/agent-chat/host-client.ts
//!
//! The daemon's HTTP client for the agent host's unix socket (spec §3.1, §6).
//!
//! Every chat route is a proxy hop: the daemon authenticates the browser and then re-issues the request over
//! `<appdir>/daemon/agent-host.sock` with the 0600 shared token. Nothing here is ever reachable from a browser.
//!
//! Two shapes, because the surface has two: `json()` for a bounded request/response (commands, reads, health) and `open()` for the
//! long-lived NDJSON streams of §6.3, which must be piped with backpressure and cancelled the moment the client disconnects.
use super::host_directory::{HostDirectory, HostEndpoint};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::{AGENT_HOST_AUTH_HEADER, AGENT_HOST_HTTP_HOST, agent_host_auth_value};
use rt::abort::AbortSignal;
use rt::http::{self, ClientRequest, HttpHeaders, RequestOptions};
use rt::promise::Deferred;
use rt::stream::{Bytes, Readable};
use rt::{Error, ErrorClass, json, str16};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::borrow::Cow;
use std::cell::RefCell;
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["cause", "code", "name"]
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
        let Some(token) = (self.opts.token)().filter(|token| !token.is_empty()) else {
            return Err(HostUnavailableError::new("The agent host has no token yet.").into());
        };
        let timeout_ms = init.timeout_ms.unwrap_or(HOST_REQUEST_TIMEOUT_MS);
        let mut headers: IndexMap<String, String> = IndexMap::from([
            ("host".to_owned(), AGENT_HOST_HTTP_HOST.to_owned()),
            (AGENT_HOST_AUTH_HEADER.to_owned(), agent_host_auth_value(&token)),
        ]);
        headers.extend(init.headers);
        let body_length = match &init.body {
            Some(HostBody::Text(text)) => Some(text.len()),
            Some(HostBody::Bytes(bytes)) => Some(bytes.len()),
            _ => None,
        };
        if let Some(length) = body_length {
            headers.insert("content-length".to_owned(), length.to_string());
        }
        let answer = Deferred::<rt::Result<HostStream>>::new();
        let req = http::request(RequestOptions {
            socket_path: Some(self.opts.socket_path.clone()),
            path: Some(path.to_owned()),
            method: Some(method.to_owned()),
            headers: headers.into_iter().collect::<HttpHeaders>().into(),
            ..Default::default()
        })?;
        // The listeners reach the request through this slot, emptied once it closed, so no cycle keeps it alive.
        let slot = Rc::new(RefCell::new(Some(req.clone())));
        {
            let slot = slot.clone();
            req.once_close(move || drop(slot.take()));
        }
        let destroy = move |slot: &RefCell<Option<ClientRequest>>, error: Option<&Error>| {
            let req = slot.borrow().clone();
            match (req, error) {
                (Some(req), Some(error)) => req.destroy_with(error.clone()),
                (Some(req), None) => req.destroy(),
                (None, _) => {}
            }
        };
        let fail = {
            let (answer, slot) = (answer.clone(), slot.clone());
            Rc::new(move |error: &Error| {
                if answer.is_settled() {
                    return;
                }
                answer.resolve(Err(if error.is::<HostUnavailableError>() { error.clone() } else { unavailable(error) }));
                destroy(&slot, None);
            })
        };
        {
            let (answer, slot) = (answer.clone(), slot.clone());
            req.on_response(move |res| {
                if answer.is_settled() {
                    res.resume();
                    return;
                }
                // The headers are in; from here the body is the caller's problem and a header deadline must not fire against a
                // long-lived stream.
                let req = slot.borrow().clone();
                if let Some(req) = req {
                    req.set_timeout(0);
                }
                let (body, slot) = (res.clone(), slot.clone());
                answer.resolve(Ok(HostStream {
                    status: res.status_code().into(),
                    body: res.clone().into(),
                    abort: Rc::new(move || {
                        body.destroy();
                        destroy(&slot, None);
                    }),
                }));
            });
        }
        // A wedged host must not pin a route open. Applies to the header phase only: cleared above once the response starts.
        if timeout_ms > 0 {
            let fail = fail.clone();
            req.set_timeout_cb(timeout_ms, move || fail(&HostUnavailableError::new("agent host request timed out").into()));
        }
        {
            let fail = fail.clone();
            req.on_error(move |error| fail(error));
        }
        if let Some(signal) = init.signal {
            if signal.aborted() {
                fail(&HostUnavailableError::new("request aborted before it was sent").into());
                return answer.promise().await;
            }
            let (answer, slot, fail) = (answer.clone(), slot.clone(), fail.clone());
            signal.on_abort(move |_| {
                if answer.is_settled() {
                    destroy(&slot, None);
                    return;
                }
                fail(&HostUnavailableError::new("request aborted").into());
            });
        }
        match init.body {
            Some(HostBody::Stream(body)) => {
                // A body error can fire AFTER the headers came back (the host answers as soon as it starts reading), and `fail`
                // no-ops once settled, so destroy the request explicitly or the half-written upload stays open until the host's
                // own timeout. Covers both an aborting client and the §6.3 byte cap tripping mid-stream.
                body.on_error(move |error| {
                    destroy(&slot, Some(error));
                    fail(error);
                });
                body.pipe(&req);
            }
            Some(HostBody::Text(text)) => req.end_with(text),
            Some(HostBody::Bytes(bytes)) => req.end_with(bytes),
            None => req.end(),
        }
        drop(req);
        answer.promise().await
    }
    async fn json(&self, method: &str, path: &str, body: Option<Value>, init: HostJsonInit) -> rt::Result<HostJsonResponse> {
        let payload = body.map(|body| json::stringify(&body));
        let headers = match &payload {
            Some(_) => IndexMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            None => IndexMap::new(),
        };
        let init = HostOpenInit { body: payload.map(HostBody::Text), headers, timeout_ms: init.timeout_ms, signal: None };
        let stream = self.open(method, path, init).await?;
        // A bounded call must stay bounded in memory too: `GET …/thread` is a whole snapshot and is unbounded by construction, so
        // a runaway host could otherwise push the daemon into an OOM one read at a time.
        let too_long = || HostUnavailableError::new(format!("agent host response exceeded {HOST_RESPONSE_LIMIT_BYTES} bytes")).into();
        let body = match read_body(&stream, HOST_RESPONSE_LIMIT_BYTES, too_long).await {
            Ok(body) => body,
            Err(error) => {
                stream.abort();
                return Err(unavailable(&error));
            }
        };
        let raw = rt::stream::text(&body).into_owned();
        let value = if str16::trim(&raw).is_empty() { None } else { parsed(&raw) };
        Ok(HostJsonResponse { status: stream.status, value, raw })
    }
}

/// `new HostUnavailableError(error.message, error)`.
fn unavailable(error: &Error) -> Error {
    HostUnavailableError::with_cause(error.message(), error.clone()).into()
}

/// `JSON.parse`, `None` for `null` and for what is not JSON.
fn parsed(raw: &str) -> Option<Value> {
    json::parse(raw).ok().filter(|value| !value.is_null())
}

/// The whole body; `too_long()` once it passes `limit` bytes. A failure leaves the stream to be aborted.
async fn read_body(stream: &HostStream, limit: usize, too_long: impl Fn() -> Error) -> rt::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut chunks = stream.body.iter();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > limit {
            return Err(too_long());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

// Routing over several hosts (spec 2026-11-01 P2.4 R24)

/// The host-only 409 answers that mean "ask another host". Neither code is ever answered to a client.
#[derive(Clone, Debug, PartialEq)]
enum Misroute {
    ThreadNotOwned,
    HostRetiring,
    /// A `THREAD_NOT_OWNED` about another thread than the path's (`detail.threadId`): a request that touches a second thread (a
    /// fork's source, a lineage link) which another host owns. Nothing to re-route the path's thread for: it answers 503, never
    /// the host's code, and marks nothing stale.
    OtherThread(String),
}

/// The id in `/threads/<encoded id>` followed by `/`, `?` or the end; never `POST /threads` (create).
fn thread_id_of_path(path: &str) -> Option<String> {
    let found = rt::re!("^\\/threads\\/([^/?#]+)").exec(path)?;
    // Not an id any host could own: the primary answers it as it answers any malformed path.
    rt::uri::decode_uri_component(found.get(1)?).ok()
}

fn misroute_of(status: i64, value: Option<&Value>, path_thread_id: Option<&str>) -> Option<Misroute> {
    if status != 409 {
        return None;
    }
    let error = value?.get("error")?;
    match error.get("code")?.as_str()? {
        "THREAD_NOT_OWNED" => match error.get("detail").and_then(|detail| detail.get("threadId")).and_then(Value::as_str) {
            Some(touched) if Some(touched) != path_thread_id => Some(Misroute::OtherThread(touched.to_owned())),
            _ => Some(Misroute::ThreadNotOwned),
        },
        "HOST_RETIRING" => Some(Misroute::HostRetiring),
        _ => None,
    }
}

struct Answer<R> {
    misroute: Option<Misroute>,
    result: R,
}

/// A 409's headers are in before its body: read the (small) envelope to tell a misroute from any other conflict. Any other answer
/// is handed back untouched; another 409 is handed back as a replay of the bytes read, so the caller reads it exactly as it would
/// have.
async fn inspect_stream(stream: HostStream, path_thread_id: Option<&str>) -> rt::Result<Answer<HostStream>> {
    if stream.status != 409 {
        return Ok(Answer { misroute: None, result: stream });
    }
    let too_long = || Error::new("agent host 409 body is not an error envelope");
    let raw = match read_body(&stream, MISROUTE_BODY_LIMIT_BYTES, too_long).await {
        Ok(raw) => raw,
        Err(error) => {
            stream.abort();
            return Err(unavailable(&error));
        }
    };
    let value = parsed(&rt::stream::text(&raw));
    let misroute = misroute_of(stream.status, value.as_ref(), path_thread_id);
    if misroute.is_some() {
        stream.abort();
        return Ok(Answer { misroute, result: stream });
    }
    let body = Readable::from_chunks([Bytes::from(raw)]);
    Ok(Answer { misroute: None, result: HostStream { status: stream.status, body, abort: stream.abort } })
}

fn misrouted(endpoint: &HostEndpoint, misroute: &Misroute, path: &str) -> Error {
    let what = match misroute {
        Misroute::ThreadNotOwned => "THREAD_NOT_OWNED".to_owned(),
        Misroute::HostRetiring => "HOST_RETIRING".to_owned(),
        Misroute::OtherThread(id) => format!("THREAD_NOT_OWNED for thread {id}"),
    };
    HostUnavailableError::new(format!("agent host generation {} answered {what} on {path}", endpoint.generation)).into()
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
impl RoutingHostClient {
    async fn route<R>(
        &self,
        path: &str,
        replayable: bool,
        send: impl AsyncFn(Rc<dyn HostClient>) -> rt::Result<R>,
        inspect: impl AsyncFn(R, Option<&str>) -> rt::Result<Answer<R>>,
    ) -> rt::Result<R> {
        let thread_id = thread_id_of_path(path);
        let thread_id = thread_id.as_deref();
        let first = self.resolve(thread_id).await?;
        let answer = inspect(send(first.client.clone()).await?, thread_id).await?;
        let Some(misroute) = answer.misroute else { return Ok(answer.result) };
        // Another thread than the path's belongs elsewhere: re-routing this one would not help.
        if matches!(misroute, Misroute::OtherThread(_)) {
            return Err(misrouted(&first, &misroute, path));
        }
        if !replayable {
            self.note_stale(thread_id, &first, &misroute);
            return Err(misrouted(&first, &misroute, path));
        }
        let second = self.reroute(thread_id, &first, &misroute, path).await?;
        let retried = inspect(send(second.client.clone()).await?, thread_id).await?;
        let Some(misroute) = retried.misroute else { return Ok(retried.result) };
        self.note_stale(thread_id, &second, &misroute);
        Err(misrouted(&second, &misroute, path))
    }

    async fn resolve(&self, thread_id: Option<&str>) -> rt::Result<HostEndpoint> {
        let endpoint = match thread_id {
            None => self.directory.primary(),
            Some(id) => self.directory.host_for_thread(id).await.map_err(|error| unavailable(&error))?,
        };
        endpoint.ok_or_else(|| HostUnavailableError::new("No agent host is ready.").into())
    }

    /// Where the one retry goes, or a [`HostUnavailableError`] when nowhere new can take it.
    async fn reroute(&self, thread_id: Option<&str>, from: &HostEndpoint, misroute: &Misroute, path: &str) -> rt::Result<HostEndpoint> {
        if *misroute == Misroute::HostRetiring {
            // The same host again would only refuse again.
            let primary = self.directory.primary().filter(|primary| primary.generation != from.generation);
            return primary.ok_or_else(|| misrouted(from, misroute, path));
        }
        // A global route has no thread to re-resolve.
        let Some(id) = thread_id else { return Err(misrouted(from, misroute, path)) };
        self.directory.ownership_stale(id, from.generation).await.map_err(|error| unavailable(&error))?;
        self.resolve(thread_id).await
    }

    /// A misroute that is not retried still tells the directory, so the next request routes right.
    fn note_stale(&self, thread_id: Option<&str>, endpoint: &HostEndpoint, misroute: &Misroute) {
        let (Misroute::ThreadNotOwned, Some(id)) = (misroute, thread_id) else { return };
        let (directory, id, generation) = (self.directory.clone(), id.to_owned(), endpoint.generation);
        rt::spawn(async move {
            let _ = directory.ownership_stale(&id, generation).await;
        })
        .detach();
    }
}
#[async_trait(?Send)]
impl HostClient for RoutingHostClient {
    async fn open(&self, method: &str, path: &str, init: HostOpenInit) -> rt::Result<HostStream> {
        let replayable = !matches!(init.body, Some(HostBody::Stream(_)));
        self.route(path, replayable, async |client| client.open(method, path, init.clone()).await, inspect_stream).await
    }
    async fn json(&self, method: &str, path: &str, body: Option<Value>, init: HostJsonInit) -> rt::Result<HostJsonResponse> {
        self.route(
            path,
            true,
            async |client| client.json(method, path, body.clone(), init).await,
            async |response: HostJsonResponse, thread_id| {
                Ok(Answer { misroute: misroute_of(response.status, response.value.as_ref(), thread_id), result: response })
            },
        )
        .await
    }
}
