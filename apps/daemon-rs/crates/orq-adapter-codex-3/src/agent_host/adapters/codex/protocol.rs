//! Port of apps/daemon/src/agent-host/adapters/codex/protocol.ts
//!
//! Codex adapter: the `codex app-server` NDJSON peer (spec §4.5 Codex "Transport", §3.1).
//!
//! Ported from T3 Code (MIT): `packages/effect-codex-app-server/src/protocol.ts` and `client.ts`.
//!
//! Four facts about this protocol that shape everything below:
//!
//! 1. **There is no `jsonrpc` field.** A request is `{id, method, params?}`, a response `{id, result}` or `{id, error}`, a
//!    notification `{method, params?}`.
//! 2. **The two id spaces are independent.** Server→client request ids start at **0** per connection and increment over *all*
//!    server requests regardless of method; the client's own ids also start low. They are disambiguated only by direction, so
//!    one map keyed by id for both directions mis-routes (fixtures README observation 15).
//! 3. **Inbound server requests must not block the read loop.** A handler is started and awaited off the loop, because an
//!    approval can be parked for minutes. The real bound is a **32 in-flight server-request cap**, beyond which the peer is
//!    answered `-32001`.
//! 4. **There are no request timeouts at all.** Callers add their own deadlines (`support/deadline.rs`), and termination fails
//!    every pending request exactly once, after which later sends fail fast.
use super::generated::{ClientNotificationMethod, ClientRequestOf, SERVER_REQUEST_METHODS, ServerRequestMethod, ServerRequestOf, protocol::RequestId};
use async_trait::async_trait;
use orq_agent_host_support_1::agent_host::support::ndjson::{NdjsonLineReader, parse_ndjson_line};
use rt::stream::{AnyStream, Readable, Writable};
use rt::{Deferred, Error, ErrorClass, Promise, Result, json};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

/// Beyond this many concurrently parked server→client requests the peer is answered `-32001` rather than queued: an unbounded
/// parked set is how one wedged approval turns into a host-wide leak.
const MAX_IN_FLIGHT_SERVER_REQUESTS: usize = 32;

/// The code T3 answers when the cap is hit. Codex has no reserved meaning for it.
const TOO_MANY_REQUESTS_CODE: i64 = -32001;
const TOO_MANY_REQUESTS_MESSAGE: &str = "Too many Codex requests are already active.";

/// Every unhandled server→client request is refused with this (§4.5).
const METHOD_NOT_FOUND_CODE: i64 = -32601;
const METHOD_NOT_FOUND_MESSAGE: &str = "methodNotFound";

/// A JSON-RPC error object as this server spells it: no `jsonrpc`, no `data` guarantee.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexRpcErrorShape {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

/// A failure answered by the peer.
///
/// **Never classify a Codex failure by code**: every request error observed on 0.154.0 is `-32600`, including the ones JSON-RPC
/// would spell `-32601` or `-32602`; only the message distinguishes "bad shape" from "bad state" (fixtures README observation 13).
#[derive(Clone, Debug, PartialEq)]
pub struct CodexRpcError {
    pub code: i64,
    pub method: String,
    pub data: Option<Value>,
    /// The peer's own words, without our `<method> failed:` prefix: what a refusal the user caused is shown as ("…: no goal
    /// exists", goals §6.2.3).
    pub provider_message: String,
}

impl CodexRpcError {
    /// `new CodexRpcError(method, error)`.
    pub fn new(method: impl Into<String>, error: CodexRpcErrorShape) -> Self {
        Self { code: error.code, method: method.into(), data: error.data, provider_message: error.message }
    }
}

impl ErrorClass for CodexRpcError {
    fn name(&self) -> Cow<'static, str> {
        "CodexRpcError".into()
    }
    fn message(&self) -> String {
        format!("{} failed: {}", self.method, self.provider_message)
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        props.insert("code".into(), self.code.into());
        props.insert("method".into(), self.method.clone().into());
        if let Some(data) = &self.data {
            props.insert("data".into(), data.clone());
        }
        props.insert("providerMessage".into(), self.provider_message.clone().into());
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "method", "data", "providerMessage", "name"]
    }
}

/// Does this rejection mean "there was nothing left to interrupt"?
///
/// `turn/interrupt` answers a turn that settled underneath us, and a turn id the server never knew, with a hard `-32600 "no
/// active turn to interrupt"` (fixtures README obs. 5). That is a benign race: the user's Stop got what they asked for.
///
/// It must be matched on the MESSAGE, never on the code alone: the very same method answers a malformed call with `-32600` too,
/// and treating the whole code as benign would report our own protocol bug as a successful Stop while the model kept running.
pub fn is_no_active_turn_error(error: &Error) -> bool {
    let Some(error) = error.downcast_ref::<CodexRpcError>() else { return false };
    let message = error.message().to_lowercase();
    message.contains("no active turn") || message.contains("unknown turn")
}

/// Raised on every pending request when the transport is torn down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexTransportClosedError {
    pub reason: String,
}

impl CodexTransportClosedError {
    /// `new CodexTransportClosedError(reason)`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

impl ErrorClass for CodexTransportClosedError {
    fn name(&self) -> Cow<'static, str> {
        "CodexTransportClosedError".into()
    }
    fn message(&self) -> String {
        format!("codex app-server transport closed: {}", self.reason)
    }
}

/// Returned by a handler to answer the peer with a specific JSON-RPC error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexRequestRefusal {
    pub code: i64,
    pub message: String,
}

impl CodexRequestRefusal {
    /// `new CodexRequestRefusal(code, message)`.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    /// The refusal of a method this client does not handle.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(METHOD_NOT_FOUND_CODE, format!("{METHOD_NOT_FOUND_MESSAGE}: {method}"))
    }
    /// `-32602` with this message.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }
}

impl ErrorClass for CodexRequestRefusal {
    fn name(&self) -> Cow<'static, str> {
        "CodexRequestRefusal".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        [("code".to_owned(), self.code.into())].into_iter().collect()
    }
}

/// Returned by a handler to leave a server request UNANSWERED, once the wait on it has ended: the server named it in
/// `serverRequest/resolved`, or the turn or thread that asked is over. Whether the server still holds such a request is read from
/// its binary, not captured (fixtures README observation 20); holding it, it has no turn left to hand the answer to, and not
/// holding it, an answer lands on nothing, so writing none is safe either way. The request still leaves the in-flight set, so
/// neither the cap nor [`CodexPeer::when_server_requests_settled`] counts it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexRequestWithdrawn {
    pub reason: String,
}

impl CodexRequestWithdrawn {
    /// `new CodexRequestWithdrawn(reason)`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

impl ErrorClass for CodexRequestWithdrawn {
    fn name(&self) -> Cow<'static, str> {
        "CodexRequestWithdrawn".into()
    }
    fn message(&self) -> String {
        format!("the wait on this request has ended: {}", self.reason)
    }
}

/// One decoded server→client request, before a handler has answered it.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexServerRequest {
    pub id: RequestId,
    pub method: ServerRequestMethod,
    /// `params` as it came; `None` when the frame has no such key. Read it with [`Self::params_as`].
    pub params: Option<Value>,
}

impl CodexServerRequest {
    /// The params as the type the catalogue gives `M`: `request.params_as::<server_request::ItemToolCall>()`. Absent keys read as
    /// their defaults, and an absent `params` as `{}`.
    pub fn params_as<M: ServerRequestOf>(&self) -> Result<M::Params> {
        let params = self.params.clone().unwrap_or_else(|| Value::Object(Map::new()));
        Ok(serde_json::from_value(params)?)
    }
}

/// What a [`CodexPeer`] hands its owner. None of these is called while the peer holds a borrow, so they may call it back.
#[async_trait(?Send)]
pub trait CodexPeerHandlers {
    /// Answer one server→client request. `Ok` sends `{id, result}`; a [`CodexRequestRefusal`] sends that error, a
    /// [`CodexRequestWithdrawn`] sends nothing (the wait on it has ended), and any other error is reported as `-32603`.
    ///
    /// Started synchronously on the read loop, awaited off it. An unhandled method must be refused with `-32601`, which the
    /// server treats as "the model was refused", never as a protocol violation (fixtures README observation 14).
    async fn on_request(&self, request: CodexServerRequest) -> Result<Value>;
    /// One server notification, whatever its method (one this build does not know included); `params` is `None` when the frame has
    /// no such key. Never awaited: a slow consumer must not stall the loop. An `Err` goes to [`Self::on_unknown_frame`].
    fn on_notification(&self, method: &str, params: Option<&Value>) -> Result<()>;
    /// A frame that is neither a known request, a response to one of ours, nor a known notification. Surfaced, **never** dropped
    /// by a catch-all (§10).
    fn on_unknown_frame(&self, frame: &Value, reason: &str);
    /// A line that did not parse as JSON.
    fn on_malformed_line(&self, line: &str, error: &Error);
}

/// Which way a frame went, for [`CodexPeerOptions::on_frame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexFrameDirection {
    Send,
    Recv,
}

impl CodexFrameDirection {
    /// `"send"` or `"recv"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Recv => "recv",
        }
    }
}

/// What a [`CodexPeer`] runs on.
pub struct CodexPeerOptions {
    pub stdin: Writable,
    pub stdout: Readable,
    pub handlers: Rc<dyn CodexPeerHandlers>,
    /// Every outbound and inbound frame, for `raw.ndjson`. Best-effort. An unwritten frame is never recorded as sent.
    pub on_frame: Option<Rc<dyn Fn(CodexFrameDirection, &Value)>>,
}

/// One of our requests, waiting for its reply.
struct PendingRequest {
    method: String,
    settle: Box<dyn FnOnce(Result<Value>)>,
}

/// A live NDJSON peer over one child's stdio. Shared as `Rc<CodexPeer>`; `stdout`'s listeners hold it, and it does not hold
/// `stdout`.
///
/// Nothing here has a timeout: `with_deadline` at the call site is what bounds a wait, so a slow provider is the caller's problem
/// and never a silent hang in the transport (§3.1).
pub struct CodexPeer {
    stdin: Writable,
    handlers: Rc<dyn CodexPeerHandlers>,
    on_frame: Option<Rc<dyn Fn(CodexFrameDirection, &Value)>>,
    reader: NdjsonLineReader,
    /// By id, so in the order they were sent.
    pending: RefCell<BTreeMap<i64, PendingRequest>>,
    /// The ids as JSON text, which keeps `1` and `"1"` apart.
    in_flight_server_requests: RefCell<HashSet<String>>,
    settled_waiters: RefCell<Vec<Deferred<()>>>,
    next_id: Cell<i64>,
    closed_reason: RefCell<Option<String>>,
}

impl CodexPeer {
    /// Attach to the child's stdio and start reading.
    pub fn new(options: CodexPeerOptions) -> Rc<Self> {
        let CodexPeerOptions { stdin, stdout, handlers, on_frame } = options;
        let peer = Rc::new(Self {
            stdin,
            handlers,
            on_frame,
            reader: NdjsonLineReader::new(),
            pending: RefCell::default(),
            in_flight_server_requests: RefCell::default(),
            settled_waiters: RefCell::default(),
            next_id: Cell::new(1),
            closed_reason: RefCell::default(),
        });
        let reading = peer.clone();
        stdout.on_data(move |chunk| {
            for line in reading.reader.push(chunk) {
                reading.handle_line(&line);
            }
        });
        let ending = peer.clone();
        stdout.on_end(move || {
            for line in ending.reader.flush() {
                ending.handle_line(&line);
            }
        });
        peer
    }

    /// Whether [`Self::close`] has run.
    pub fn is_closed(&self) -> bool {
        self.closed_reason.borrow().is_some()
    }

    /// Resolve once every parked server request has been **answered on the wire**; at once when there is none, or when closed.
    ///
    /// Settling a request resolves its handler's future, but the reply is only written on the microtask that follows, so a caller
    /// that settles and then immediately sends `turn/interrupt` would put the interrupt on the wire FIRST. §4.1's "settle before
    /// interrupt" is an ordering guarantee about the bytes, so the interrupt path awaits this.
    pub fn when_server_requests_settled(&self) -> Promise<()> {
        if self.in_flight_server_requests.borrow().is_empty() || self.is_closed() {
            return Promise::resolved(());
        }
        let waiter = Deferred::new();
        let settled = waiter.promise();
        self.settled_waiters.borrow_mut().push(waiter);
        settled
    }

    /// Send a client→server request, on the wire before this returns, and resolve with its reply:
    /// `peer.request::<client_request::ThreadStart>(params)`.
    ///
    /// Fails with [`CodexRpcError`] when the peer answers an error, and with [`CodexTransportClosedError`] when the transport is
    /// already, or becomes, closed. A method whose params type is `()` is sent without a `params` key.
    pub fn request<M: ClientRequestOf>(&self, params: M::Params) -> Promise<Result<M::Result>> {
        let params = Some(json::to_value(&params)).filter(|params| !params.is_null());
        self.send(M::METHOD.as_str(), params, json::from_value)
    }

    /// [`Self::request`] without the types: the reply's `result` exactly as it came (`{}` when it has none). `params: None` leaves
    /// the key out.
    pub fn request_raw(&self, method: &str, params: Option<Value>) -> Promise<Result<Value>> {
        self.send(method, params, Ok)
    }

    fn send<T: Clone + 'static>(&self, method: &str, params: Option<Value>, read: fn(Value) -> Result<T>) -> Promise<Result<T>> {
        if let Some(reason) = &*self.closed_reason.borrow() {
            return Promise::resolved(Err(CodexTransportClosedError::new(reason.clone()).into()));
        }
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let mut frame = json!({ "id": id, "method": method });
        if let Some(params) = params {
            frame["params"] = params;
        }
        let reply = Deferred::new();
        let settle = reply.clone();
        let entry = PendingRequest {
            method: method.to_owned(),
            settle: Box::new(move |result| {
                settle.resolve(result.and_then(read));
            }),
        };
        self.pending.borrow_mut().insert(id, entry);
        if !self.write_frame(&frame) {
            self.pending.borrow_mut().remove(&id);
            let reason = self.closed_reason.borrow().clone().unwrap_or_else(|| "stdin is not writable".into());
            reply.reject(CodexTransportClosedError::new(reason).into());
        }
        reply.promise()
    }

    /// Send a client→server notification. Fire and forget; ignored once closed. `initialized` takes no params, and the server
    /// rejects an explicit `"params": null`, so `None` omits the key.
    pub fn notify(&self, method: ClientNotificationMethod, params: Option<Value>) {
        if self.is_closed() {
            return;
        }
        let mut frame = json!({ "method": method.as_str() });
        if let Some(params) = params {
            frame["params"] = params;
        }
        self.write_frame(&frame);
    }

    /// Fail every pending request **once** and refuse everything after. Called when the child exits or the session is torn down,
    /// so a running state never outlives its process (§3.1). Idempotent: the first reason stays.
    pub fn close(&self, reason: &str) {
        if self.is_closed() {
            return;
        }
        self.closed_reason.replace(Some(reason.to_owned()));
        let error: Error = CodexTransportClosedError::new(reason).into();
        let parked = self.pending.take();
        for entry in parked.into_values() {
            (entry.settle)(Err(error.clone()));
        }
        self.in_flight_server_requests.borrow_mut().clear();
        self.release_settled_waiters();
    }

    fn release_settled_waiters(&self) {
        if !self.in_flight_server_requests.borrow().is_empty() && !self.is_closed() {
            return;
        }
        for waiter in self.settled_waiters.take() {
            waiter.resolve(());
        }
    }

    // --- Read side ---

    fn handle_line(self: &Rc<Self>, line: &str) {
        let frame = match parse_ndjson_line(line) {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(error) => return self.handlers.on_malformed_line(line, &error),
        };
        self.log_frame(CodexFrameDirection::Recv, &frame);
        let Some(record) = frame.as_object() else {
            self.handlers.on_unknown_frame(&frame, "not a JSON object");
            return;
        };

        let id = record.get("id").filter(|id| !id.is_null());
        let method = record.get("method").and_then(Value::as_str);
        match (id, method) {
            (Some(id), None) => self.handle_response(&frame, record, id),
            (Some(id), Some(method)) => self.handle_server_request(&frame, record, id, method),
            (None, Some(method)) => self.handle_notification(&frame, record, method),
            (None, None) => self.handlers.on_unknown_frame(&frame, "neither a request, a response nor a notification"),
        }
    }

    fn handle_response(&self, frame: &Value, record: &Map<String, Value>, id: &Value) {
        if !id.is_number() {
            // A string id can only be a server request we did not recognise as one; our own ids are always numbers.
            self.handlers.on_unknown_frame(frame, "response with a non-numeric id");
            return;
        }
        let entry = id.as_i64().and_then(|id| self.pending.borrow_mut().remove(&id));
        let Some(entry) = entry else {
            self.handlers.on_unknown_frame(frame, &format!("response for unknown request id {}", json::string(id)));
            return;
        };
        if let Some(error) = record.get("error").filter(|error| !error.is_null()) {
            let error = CodexRpcError::new(entry.method, to_rpc_error_shape(error));
            (entry.settle)(Err(error.into()));
            return;
        }
        (entry.settle)(Ok(or_empty(record.get("result").cloned())));
    }

    fn handle_server_request(self: &Rc<Self>, frame: &Value, record: &Map<String, Value>, id: &Value, method: &str) {
        if !SERVER_REQUEST_METHODS.contains(&method) {
            // Unknown server→client request: surfaced AND refused. Degrading to "the model was refused" is documented-safe;
            // dropping it would wedge the turn.
            self.handlers.on_unknown_frame(frame, &format!("unknown server request {method}"));
            self.respond_error(id, METHOD_NOT_FOUND_CODE, &format!("{METHOD_NOT_FOUND_MESSAGE}: {method}"));
            return;
        }

        if self.in_flight_server_requests.borrow().len() >= MAX_IN_FLIGHT_SERVER_REQUESTS {
            self.respond_error(id, TOO_MANY_REQUESTS_CODE, TOO_MANY_REQUESTS_MESSAGE);
            return;
        }

        let key = json::stringify(id);
        self.in_flight_server_requests.borrow_mut().insert(key.clone());
        let request = CodexServerRequest {
            // The answer names `id` as it came; the server only ever sends numbers and strings.
            id: json::from_ref(id).unwrap_or_else(|_| RequestId::String(json::string(id))),
            method: method.into(),
            params: record.get("params").cloned(),
        };

        // Forked off the read loop on purpose: an approval parks for as long as the user takes, and the loop must keep delivering
        // notifications meanwhile.
        let (peer, id) = (self.clone(), id.clone());
        let reading = Rc::new(Cell::new(true));
        let on_read_loop = reading.clone();
        rt::spawn(async move {
            let answer = peer.handlers.on_request(request).await;
            if on_read_loop.get() {
                // An answer that was ready at once is still written after the rest of the chunk was read, as `await` does.
                rt::promise::after_microtasks(1).await;
            }
            match answer {
                Ok(result) => peer.respond_result(&id, result),
                // The wait on it has ended: nothing is written (see the class).
                Err(error) if error.is::<CodexRequestWithdrawn>() => {}
                Err(error) => match error.downcast_ref::<CodexRequestRefusal>() {
                    Some(refusal) => peer.respond_error(&id, refusal.code, &refusal.message),
                    None => peer.respond_error(&id, -32603, &describe_error(&error)),
                },
            }
            peer.in_flight_server_requests.borrow_mut().remove(&key);
            peer.release_settled_waiters();
        })
        .detach();
        reading.set(false);
    }

    fn handle_notification(&self, frame: &Value, record: &Map<String, Value>, method: &str) {
        if let Err(error) = self.handlers.on_notification(method, record.get("params")) {
            // A consumer that fails must not take the read loop down with it.
            self.handlers.on_unknown_frame(frame, &format!("notification handler threw: {}", describe_error(&error)));
        }
    }

    // --- Write side ---

    fn respond_result(&self, id: &Value, result: Value) {
        self.write_frame(&json!({ "id": id, "result": or_empty(Some(result)) }));
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str) {
        self.write_frame(&json!({ "id": id, "error": { "code": code, "message": message } }));
    }

    fn write_frame(&self, frame: &Value) -> bool {
        if self.is_closed() {
            return false;
        }
        let Ok(mut line) = json::try_stringify(frame, "") else { return false };
        line.push('\n');
        if self.stdin.destroyed() || self.stdin.writable_ended() {
            // Logged AFTER the writability check, so an unwritten frame is never recorded as sent (Q1 finding 33).
            return false;
        }
        self.stdin.write(line);
        self.log_frame(CodexFrameDirection::Send, frame);
        true
    }

    fn log_frame(&self, direction: CodexFrameDirection, frame: &Value) {
        if let Some(on_frame) = &self.on_frame {
            on_frame(direction, frame);
        }
    }
}

/// `value ?? {}`.
fn or_empty(value: Option<Value>) -> Value {
    value.filter(|value| !value.is_null()).unwrap_or_else(|| json!({}))
}

fn to_rpc_error_shape(value: &Value) -> CodexRpcErrorShape {
    if !value.is_object() && !value.is_array() {
        return CodexRpcErrorShape { code: -32603, message: json::string(value), data: None };
    }
    let code = value.get("code").and_then(|code| code.as_i64().or_else(|| code.as_f64().map(|code| code as i64)));
    let message = value.get("message").and_then(Value::as_str).map(str::to_owned);
    CodexRpcErrorShape {
        code: code.unwrap_or(-32603),
        message: message.unwrap_or_else(|| json::stringify(value)),
        data: value.get("data").cloned(),
    }
}

/// An error's message.
pub fn describe_error(error: &Error) -> String {
    error.message().to_string()
}

#[cfg(test)]
#[path = "protocol_test.rs"]
mod protocol_test;
