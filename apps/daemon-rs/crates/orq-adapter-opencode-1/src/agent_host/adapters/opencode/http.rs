//! Port of apps/daemon/src/agent-host/adapters/opencode/http.ts
//!
//! Agent host: the OpenCode HTTP client (spec §4.5 OpenCode).
//!
//! Plain `fetch`, not `@opencode-ai/sdk`: every call the adapter makes is one of ~20 routes captured verbatim in
//! `apps/daemon/test/fixtures/opencode/`, so a hand-rolled client is both smaller and pinned to what the server actually answers.
//!
//! Three rules hold for every call:
//! - **Every call has a deadline** (§3.1). `with_deadline` aborts the underlying fetch through its signal, so an expired window frees
//!   the socket too.
//! - **Auth is `Basic base64("opencode:<password>")`, exactly**: the literal username is checked and the empty-username form is rejected
//!   (fixtures README observation 20). `/global/health` is behind the same gate, so the post-start version check already carries the
//!   credential.
//! - **The directory travels per request** (§4.5 "there is no cwd on the process"), as `?directory=` on every method. The header form
//!   works too, but the query is what the captures used on GET and HEAD.
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::fetch::{FetchFn, Response, global_fetch};
use rt::{Error, ErrorClass, Promise, Result, json, str16};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// A non-2xx answer, carrying the status and the parsed body.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeHttpError {
    pub method: String,
    pub path: String,
    pub status: i64,
    /// `None` when the answer had none.
    pub body: Option<Value>,
    /// What the message ends with.
    pub detail: String,
}

impl ErrorClass for OpenCodeHttpError {
    fn name(&self) -> Cow<'static, str> {
        "OpenCodeHttpError".into()
    }
    fn message(&self) -> String {
        format!("opencode {} {} -> {}: {}", self.method, self.path, self.status, self.detail)
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_owned(), self.status.into())]);
        props.extend(self.body.clone().map(|body| ("body".to_owned(), body)));
        props.extend([("method".to_owned(), self.method.clone().into()), ("path".to_owned(), self.path.clone().into())]);
        props
    }
}

/// A transport failure: the server went away, DNS, a reset socket.
struct OpenCodeTransportError {
    method: String,
    path: String,
    cause: Error,
}

impl ErrorClass for OpenCodeTransportError {
    fn name(&self) -> Cow<'static, str> {
        "OpenCodeTransportError".into()
    }
    fn message(&self) -> String {
        let detail = match str16::trim(self.cause.message()) {
            "" => self.cause.to_string(),
            message => message.to_owned(),
        };
        format!("opencode {} {} failed: {detail}", self.method, self.path)
    }
    fn cause(&self) -> Option<Error> {
        Some(self.cause.clone())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("method".to_owned(), self.method.clone().into()), ("path".to_owned(), self.path.clone().into())])
    }
}

/// Whether an error **structurally confirms** a missing session (§4.5 Resume). Only this may fall through to a fresh session; anything
/// else must propagate, or a transient blip silently resets a live thread to an empty one.
///
/// 1.18.5 makes the good case easy (`{"name":"NotFoundError","data":{…}}` with a 404) and shows exactly what this guards against: a
/// **malformed** session id answers **500** (fixtures README observation 12), which must never read as "session gone, start a new one".
/// An explicit non-404 status therefore **seals its subtree**: a wrapped `NotFoundError` name underneath a 500 does not reclassify it.
pub fn is_open_code_not_found(cause: &Error) -> bool {
    todo!()
}

/// What an [`OpenCodeClient`] talks to.
#[derive(Clone, Default)]
pub struct OpenCodeClientOptions {
    pub base_url: String,
    /// Absolute, already resolved: a bad directory is silently served, never rejected.
    pub directory: String,
    pub server_password: Option<String>,
    /// Host shutdown; every in-flight call is aborted with it.
    pub signal: Option<AbortSignal>,
    /// `fetch` by default.
    pub fetch_impl: Option<FetchFn>,
}

/// One call's options. Built with [`OpenCodeRequestOptions::new`] and its setters, or literally.
#[derive(Clone, Debug, Default)]
pub struct OpenCodeRequestOptions {
    pub timeout_ms: i64,
    /// The deadline's label; `opencode <method> <path>` by default.
    pub label: Option<String>,
    /// Sent as JSON.
    pub body: Option<Value>,
    /// A `None` value is left out.
    pub query: Option<IndexMap<String, Option<String>>>,
    pub signal: Option<AbortSignal>,
}

impl OpenCodeRequestOptions {
    /// `{ timeoutMs }`.
    pub fn new(timeout_ms: i64) -> Self {
        Self { timeout_ms, ..Self::default() }
    }
    /// `body`.
    pub fn body(mut self, body: &(impl Serialize + ?Sized)) -> Self {
        self.body = Some(json::to_value(body));
        self
    }
    /// `label`.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
    /// `query`.
    pub fn query(mut self, query: IndexMap<String, Option<String>>) -> Self {
        self.query = Some(query);
        self
    }
    /// `signal`; `None` leaves it out.
    pub fn signal(mut self, signal: impl Into<Option<AbortSignal>>) -> Self {
        self.signal = signal.into();
        self
    }
}

/// A client of one server for one directory. A clone is another handle on the same thing.
///
/// A call starts at once, awaited or not. Its answer is read into `T` (an empty body as `null`); an answer of another shape fails, where
/// TS only cast it, so a caller that tolerates one asks for a `Value` or for a type that reads anything.
#[derive(Clone)]
pub struct OpenCodeClient {
    pub base_url: String,
    pub directory: String,
    password: Option<String>,
    host_signal: Option<AbortSignal>,
    do_fetch: FetchFn,
}

impl OpenCodeClient {
    /// `new OpenCodeClient(options)`. The base URL's trailing slashes are dropped.
    pub fn new(options: OpenCodeClientOptions) -> Self {
        let OpenCodeClientOptions { base_url, directory, server_password, signal, fetch_impl } = options;
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            directory,
            password: server_password,
            host_signal: signal,
            do_fetch: fetch_impl.unwrap_or_else(global_fetch),
        }
    }

    /// The URL of `path`, with the directory and `query` on it. Fails when the base URL is none.
    pub fn url(&self, path: &str, query: Option<&IndexMap<String, Option<String>>>) -> Result<String> {
        todo!()
    }

    /// A request's headers: `accept`, the credential when there is a password, then `extra`.
    pub fn headers(&self, extra: &[(&str, &str)]) -> IndexMap<String, String> {
        todo!()
    }

    /// One call. Fails with [`OpenCodeHttpError`] on a non-2xx answer, and with `DeadlineExceededError` when the window expires.
    pub fn request<T: DeserializeOwned + Clone + 'static>(&self, method: &str, path: &str, options: OpenCodeRequestOptions) -> Promise<Result<T>> {
        todo!()
    }

    /// `GET`.
    pub fn get<T: DeserializeOwned + Clone + 'static>(&self, path: &str, options: OpenCodeRequestOptions) -> Promise<Result<T>> {
        self.request("GET", path, options)
    }

    /// `POST`.
    pub fn post<T: DeserializeOwned + Clone + 'static>(&self, path: &str, options: OpenCodeRequestOptions) -> Promise<Result<T>> {
        self.request("POST", path, options)
    }

    /// `PATCH`.
    pub fn patch<T: DeserializeOwned + Clone + 'static>(&self, path: &str, options: OpenCodeRequestOptions) -> Promise<Result<T>> {
        self.request("PATCH", path, options)
    }

    /// `DELETE`.
    pub fn delete<T: DeserializeOwned + Clone + 'static>(&self, path: &str, options: OpenCodeRequestOptions) -> Promise<Result<T>> {
        self.request("DELETE", path, options)
    }

    /// Open the SSE stream. Returns the response so the caller owns the body; the stream has no deadline by design: it is long-lived.
    pub async fn open_event_stream(&self, signal: &AbortSignal) -> Result<Response> {
        todo!()
    }
}
