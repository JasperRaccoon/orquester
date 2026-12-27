//! Port of apps/daemon/src/agent-host/adapters/grok/acp/peer.ts
//!
//! ACP client: a generic JSON-RPC 2.0 NDJSON duplex peer (spec §4.5 Grok, §10). Ported from T3 Code (MIT):
//! `packages/effect-acp/src/protocol.ts` and `client.ts`.
//!
//! One stdio pipe carries traffic in BOTH directions: we call the agent (`initialize`, `session/prompt`, …) and the agent calls us
//! (`session/request_permission`, `_x.ai/exit_plan_mode`, …). The peer is transport-agnostic on purpose: it is handed a
//! `send(line)` and is fed `handle_line(line)`, so a lifecycle test can drive it with no child process at all (§9).
//!
//! The rules the captures make load-bearing (`apps/daemon/test/fixtures/grok/`):
//! 1. **Request handlers must not block the read loop.** A handler's future runs *off* the dispatch path, so an open approval card
//!    cannot stop the next frame being parsed.
//! 2. **Every extension method exists in two spellings.** `x.ai/foo` and `_x.ai/foo` are distinct strings to a dispatcher; 1.0.34
//!    only ever used the underscore form. [`AcpPeer::register_extension`] registers both.
//! 3. **Tolerant reader, strict writer.** Outbound framing is exactly `{jsonrpc, id?, method|result|error, params?}`; inbound, a
//!    missing or wrong `jsonrpc` is warned about rather than rejected.
//! 4. **An unknown method is answered, never swallowed** (§10): a request gets `-32601`, a notification gets nothing, and both
//!    raise a warning the adapter turns into `runtime.warning`.
//! 5. **Transport death fails every in-flight request exactly once**, and every later send fails fast.
use super::errors::{ACP_ERROR_CODES, AcpErrorPayload, AcpProtocolError, AcpRpcError, AcpTransportClosedError};
use super::generated::xai::xai_method_spellings;
use indexmap::{IndexMap, IndexSet};
use rt::abort::AbortSignal;
use rt::time::Timer;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, json, num, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

rt::string_enum! {
    /// Which way a frame travelled. Stamped onto the raw log (§3.1).
    pub enum AcpFrameDirection { Send = "send", Recv = "recv" }
}

/// Serves one method the agent calls on us: the frame's `params` (`Null` when it has none) and its context. `Ok(None)` answers
/// `{}`; an [`AcpRpcError`](super::errors::AcpRpcError) is answered with its own payload, any other error as `-32603`.
pub type AcpRequestHandler = Rc<dyn Fn(Value, AcpRequestContext) -> LocalBoxFuture<'static, Result<Option<Value>>>>;
/// Observes one notification: the frame's `params` (`Null` when it has none). A failure is a warning.
pub type AcpNotificationHandler = Rc<dyn Fn(Value) -> Result<()>>;

/// What a request handler knows besides the params.
#[derive(Clone, Debug, PartialEq)]
pub struct AcpRequestContext {
    /// The method name as it arrived: which spelling, for the raw log.
    pub method: String,
    /// The JSON-RPC id, a string or a number, echoed verbatim on the reply.
    pub id: Value,
}

/// What the peer talks through. Every callback may call back into the peer.
#[derive(Clone)]
pub struct AcpPeerOptions {
    /// Write one already-serialised NDJSON line (no trailing newline needed). A failure closes the peer.
    pub send: Rc<dyn Fn(&str) -> Result<()>>,
    /// Every frame, both directions, before any interpretation. The adapter routes this at `raw.ndjson` through its redactor:
    /// `_x.ai/mcp/servers_updated` carries the host's real MCP credentials.
    pub on_frame: Option<Rc<dyn Fn(AcpFrameDirection, &Value)>>,
    /// An unknown method, a malformed line, a reply to nothing (§10): the message and its detail.
    pub on_warning: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
    /// Ids the AGENT gives requests it sends itself and then answers on our stdout: Grok's `skills-reload` / `workflows-reload`, a
    /// subagent's child session reloading its skills (fixture 15). A reply carrying one answers nothing of ours (this peer mints
    /// numeric ids only), so it is dropped, already logged raw by `on_frame`, instead of warned about as a reply to nothing.
    pub agent_own_reply_ids: Option<IndexSet<String>>,
}

impl AcpPeerOptions {
    /// `{ send }`; set the other fields as needed.
    pub fn new(send: impl Fn(&str) -> Result<()> + 'static) -> Self {
        Self { send: Rc::new(send), on_frame: None, on_warning: None, agent_own_reply_ids: None }
    }
}

/// How long a request waits, and what gives it up early.
#[derive(Clone, Default)]
pub struct AcpRequestOptions {
    /// `None`: `AGENT_HOST_DEADLINES.session_open_ms`. `Some(0)`: no deadline.
    pub timeout_ms: Option<i64>,
    /// Aborts the wait; the failure is this signal's reason.
    pub signal: Option<AbortSignal>,
}

impl AcpRequestOptions {
    /// `{ timeoutMs }`.
    pub fn timeout(timeout_ms: i64) -> Self {
        Self { timeout_ms: Some(timeout_ms), signal: None }
    }
}

/// One request of ours waiting for its reply, by the id it was sent with.
struct PendingRequest {
    method: String,
    outcome: Deferred<Result<Value>>,
    timer: Option<Timer>,
    /// The signal and the listener to take off it.
    abort: Option<(AbortSignal, u64)>,
}

/// The duplex peer. Shared as `Rc<AcpPeer>`.
pub struct AcpPeer {
    options: AcpPeerOptions,
    request_handlers: RefCell<IndexMap<String, AcpRequestHandler>>,
    notification_handlers: RefCell<IndexMap<String, AcpNotificationHandler>>,
    pending: RefCell<IndexMap<i64, PendingRequest>>,
    next_id: Cell<i64>,
    /// The [`AcpTransportClosedError`] every request fails with.
    closed_reason: RefCell<Option<Error>>,
}

impl AcpPeer {
    /// `new AcpPeer(options)`.
    pub fn new(options: AcpPeerOptions) -> Rc<Self> {
        Rc::new(Self {
            options,
            request_handlers: RefCell::default(),
            notification_handlers: RefCell::default(),
            pending: RefCell::default(),
            next_id: Cell::new(1),
            closed_reason: RefCell::new(None),
        })
    }

    /// Call a method on the agent: the frame is written before this returns, and the promise can be left alone. It resolves with
    /// the reply's `result` (`Null` when it has none; TS's `request<T>` only casts, so a caller reads what it needs off it), or
    /// fails with the reply's [`AcpRpcError`](super::errors::AcpRpcError), the deadline (`-32603`, `timed out after <n>ms`), the
    /// signal's reason or the [`AcpTransportClosedError`].
    ///
    /// On expiry the pending entry is dropped and nothing is sent: ACP's own cancellation is the `session/cancel` NOTIFICATION, and
    /// the catalog's `$/cancel_request` was never observed from this CLI in either direction. A late reply is then a warning.
    pub fn request(self: &Rc<Self>, method: &str, params: Option<Value>, options: AcpRequestOptions) -> Promise<Result<Value>> {
        if let Some(reason) = self.closed() {
            return Promise::resolved(Err(reason));
        }
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let timeout_ms = options.timeout_ms.unwrap_or(AGENT_HOST_DEADLINES.session_open_ms);
        if let Some(reason) = options.signal.as_ref().and_then(AbortSignal::reason) {
            return Promise::resolved(Err(reason));
        }

        let outcome = Deferred::new();
        let promise = outcome.promise();
        // Not unref'd: an expired deadline is what lets the adapter retire a wedged child (§3.1).
        let timer = (timeout_ms > 0).then(|| {
            let (peer, method) = (self.clone(), method.to_owned());
            rt::time::set_timeout(timeout_ms, move || {
                let payload = AcpErrorPayload::new(ACP_ERROR_CODES.internal_error, format!("timed out after {timeout_ms}ms"));
                peer.finish(id, Err(AcpRpcError::new(method, payload).into()));
            })
        });
        let abort = options.signal.map(|signal| {
            let peer = self.clone();
            let listener = signal.on_abort(move |reason| peer.finish(id, Err(reason.clone())));
            (signal, listener)
        });
        self.pending.borrow_mut().insert(id, PendingRequest { method: method.to_owned(), outcome, timer, abort });
        self.write(&call_frame(Some(id), method, params));
        promise
    }

    /// Send a notification. Fire and forget: the protocol defines no reply. Nothing once closed.
    pub fn notify(&self, method: &str, params: Option<Value>) {
        if self.closed().is_some() {
            return;
        }
        self.write(&call_frame(None, method, params));
    }

    /// Serve an exactly-named method the agent may call on us. The last handler of a name wins. The handler is called, and runs to
    /// its first pending await, inside [`handle_line`](Self::handle_line).
    pub fn on_request<F>(&self, method: &str, handler: impl Fn(Value, AcpRequestContext) -> F + 'static)
    where
        F: Future<Output = Result<Option<Value>>> + 'static,
    {
        let handler: AcpRequestHandler = Rc::new(move |params, context| Box::pin(handler(params, context)));
        self.request_handlers.borrow_mut().insert(method.to_owned(), handler);
    }

    /// Observe an exactly-named notification the agent sends us. The last handler of a name wins.
    pub fn on_notification(&self, method: &str, handler: impl Fn(Value) -> Result<()> + 'static) {
        self.notification_handlers.borrow_mut().insert(method.to_owned(), Rc::new(handler));
    }

    /// Register an `x.ai/*` extension, by its bare name, under BOTH legal spellings, unwrapping the `{method, params}` envelope T3
    /// unwraps defensively. 1.0.34 never sent the wrapped form, so nothing may *depend* on it.
    pub fn register_extension<F>(&self, bare_method: &str, handler: impl Fn(Value, AcpRequestContext) -> F + 'static)
    where
        F: Future<Output = Result<Option<Value>>> + 'static,
    {
        let bare = bare_method.to_owned();
        let handler: AcpRequestHandler = Rc::new(move |params, context| Box::pin(handler(unwrap_extension_params(params, &bare), context)));
        for spelling in xai_method_spellings(bare_method) {
            self.request_handlers.borrow_mut().insert(spelling, handler.clone());
        }
    }

    /// The notification half of [`register_extension`](Self::register_extension).
    pub fn register_extension_notification(&self, bare_method: &str, handler: impl Fn(Value) -> Result<()> + 'static) {
        let bare = bare_method.to_owned();
        let handler: AcpNotificationHandler = Rc::new(move |params| handler(unwrap_extension_params(params, &bare)));
        for spelling in xai_method_spellings(bare_method) {
            self.notification_handlers.borrow_mut().insert(spelling, handler.clone());
        }
    }

    /// Feed one NDJSON line from the agent. Never fails; what is wrong with it is a warning.
    pub fn handle_line(self: &Rc<Self>, line: &str) {
        let trimmed = str16::trim(line);
        if trimmed.is_empty() {
            return;
        }
        let parsed = json::parse(trimmed).and_then(|parsed| {
            if parsed.is_object() { Ok(parsed) } else { Err(AcpProtocolError::new("frame is not a JSON-RPC object", trimmed).into()) }
        });
        let value = match parsed {
            Ok(value) => value,
            Err(error) => {
                let line = if str16::len(trimmed) > 512 { format!("{}…", str16::slice(trimmed, 0, 512)) } else { trimmed.to_owned() };
                self.warn("acp: unparsable frame", Some(&json!({ "error": error.message(), "line": line })));
                return;
            }
        };

        if let Some(on_frame) = &self.options.on_frame {
            on_frame(AcpFrameDirection::Recv, &value);
        }
        let Value::Object(mut frame) = value else { return };

        // Tolerant reader, strict writer: a frame without `jsonrpc: "2.0"` is still dispatched, because a vendor extension that
        // omits it must not take the session down, but it is surfaced, never silently accepted (R4 #14).
        let jsonrpc = frame.get("jsonrpc");
        if jsonrpc.and_then(Value::as_str) != Some("2.0") {
            self.warn("acp: frame is not JSON-RPC 2.0", Some(&Value::Object(jsonrpc.map(|found| ("jsonrpc".to_owned(), found.clone())).into_iter().collect())));
        }

        let id = frame.get("id").filter(|id| !id.is_null()).cloned();
        if let Some(Value::String(method)) = frame.get("method") {
            let method = method.clone();
            let params = json::delete(&mut frame, "params");
            let Some(id) = id else {
                self.dispatch_notification(&method, params);
                return;
            };
            // The one place an untrusted field would otherwise escape the shape guards: an `id` that is an object, array or boolean
            // would be echoed back verbatim (Q1 #32).
            if !id.is_string() && !id.is_number() {
                self.warn("acp: request id is neither a string nor a number", Some(&json!({ "id": id })));
                return;
            }
            self.dispatch_request(method, id, params);
            return;
        }

        let Some(id) = id else {
            self.warn("acp: frame has neither a method nor an id", Some(&Value::Object(frame)));
            return;
        };
        self.dispatch_response(id, frame);
    }

    /// The transport is gone. Every in-flight request is failed exactly once and every later send fails fast (§3.1: "a dead child
    /// never leaves a running turn"). Idempotent.
    pub fn close(&self, reason: &str, detail: Option<&str>) {
        if self.closed().is_some() {
            return;
        }
        let error: Error = AcpTransportClosedError::new(reason, detail.map(str::to_owned)).into();
        *self.closed_reason.borrow_mut() = Some(error.clone());
        let ids: Vec<i64> = self.pending.borrow().keys().copied().collect();
        for id in ids {
            self.finish(id, Err(error.clone()));
        }
    }

    fn closed(&self) -> Option<Error> {
        self.closed_reason.borrow().clone()
    }

    /// Settles a request that is still waiting, once; anything later for its id does nothing.
    fn finish(&self, id: i64, outcome: Result<Value>) {
        let entry = self.pending.borrow_mut().shift_remove(&id);
        let Some(entry) = entry else { return };
        if let Some(timer) = &entry.timer {
            timer.clear();
        }
        if let Some((signal, listener)) = &entry.abort {
            signal.off(*listener);
        }
        entry.outcome.resolve(outcome);
    }

    fn dispatch_notification(&self, method: &str, params: Option<Value>) {
        let handler = self.notification_handlers.borrow().get(method).cloned();
        let Some(handler) = handler else {
            // §10: surfaced, never dropped by a catch-all. A notification has no reply, so the warning is the whole surface.
            self.warn(&format!("acp: unhandled notification {method}"), summarise_payload(params.as_ref()).as_ref());
            return;
        };
        if let Err(error) = handler(params.unwrap_or(Value::Null)) {
            self.warn(&format!("acp: notification handler for {method} threw"), Some(&json!({ "error": error.message() })));
        }
    }

    fn dispatch_request(self: &Rc<Self>, method: String, id: Value, params: Option<Value>) {
        let handler = self.request_handlers.borrow().get(&method).cloned();
        let Some(handler) = handler else {
            self.warn(&format!("acp: unknown method {method}"), summarise_payload(params.as_ref()).as_ref());
            self.respond_error(id, AcpErrorPayload::new(ACP_ERROR_CODES.method_not_found, "Method not found"));
            return;
        };
        let peer = self.clone();
        let reading = Rc::new(Cell::new(true));
        let on_read_loop = reading.clone();
        rt::spawn(async move {
            let answer = handler(params.unwrap_or(Value::Null), AcpRequestContext { method, id: id.clone() }).await;
            if on_read_loop.get() {
                // An answer that was ready at once is still written after the lines already read were dispatched, as `await` does. One that
                // was waited for goes out when it is there: a cancel that follows its settling must not overtake it.
                rt::promise::after_microtasks(1).await;
            }
            match answer {
                Ok(result) => peer.respond_result(id, result.unwrap_or_else(|| json!({}))),
                Err(error) => peer.respond_error(
                    id,
                    match error.downcast_ref::<AcpRpcError>() {
                        Some(rpc) => rpc.to_payload(),
                        None => AcpErrorPayload::new(ACP_ERROR_CODES.internal_error, error.message()),
                    },
                ),
            }
        })
        .detach();
        reading.set(false);
    }

    fn dispatch_response(&self, frame_id: Value, mut frame: Map<String, Value>) {
        let id = num::number_value(&frame_id);
        let id = num::is_integer(id).then_some(id as i64);
        let method = id.and_then(|id| self.pending.borrow().get(&id).map(|entry| entry.method.clone()));
        let (Some(id), Some(method)) = (id, method) else {
            if let (Value::String(id), Some(own)) = (&frame_id, &self.options.agent_own_reply_ids)
                && own.contains(id)
            {
                return;
            }
            // A reply to a request whose deadline already expired, or one we never sent. Neither is fatal; both must be visible.
            self.warn("acp: response for an unknown request id", Some(&json!({ "id": frame_id })));
            return;
        };
        if let Some(error) = frame.get("error").filter(|error| !error.is_null()) {
            self.finish(id, Err(AcpRpcError::new(method, to_error_payload(error)).into()));
            return;
        }
        self.finish(id, Ok(json::delete(&mut frame, "result").unwrap_or(Value::Null)));
    }

    fn respond_result(&self, id: Value, result: Value) {
        if self.closed().is_some() {
            return;
        }
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn respond_error(&self, id: Value, error: AcpErrorPayload) {
        if self.closed().is_some() {
            return;
        }
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    fn write(&self, frame: &Value) {
        if let Some(on_frame) = &self.options.on_frame {
            on_frame(AcpFrameDirection::Send, frame);
        }
        if let Err(error) = (self.options.send)(&json::stringify(frame)) {
            self.close("acp: transport write failed", Some(error.message()));
        }
    }

    fn warn(&self, message: &str, detail: Option<&Value>) {
        if let Some(on_warning) = &self.options.on_warning {
            on_warning(message, detail);
        }
    }
}

/// `{ jsonrpc, id?, method, params? }`.
fn call_frame(id: Option<i64>, method: &str, params: Option<Value>) -> Value {
    let mut frame = Map::new();
    frame.insert("jsonrpc".into(), "2.0".into());
    if let Some(id) = id {
        frame.insert("id".into(), id.into());
    }
    frame.insert("method".into(), method.into());
    if let Some(params) = params {
        frame.insert("params".into(), params);
    }
    Value::Object(frame)
}

/// T3 unwraps a `{method, params}` envelope around extension params. 1.0.34 always sent them unwrapped, so this only ever fires on a
/// hypothetical newer CLI, and only when the inner `method` really names this extension, so a payload that happens to carry a
/// `method` field of its own is left alone.
fn unwrap_extension_params(mut params: Value, bare_method: &str) -> Value {
    let Some(record) = params.as_object_mut() else {
        return params;
    };
    let names_this = record.get("method").and_then(Value::as_str).is_some_and(|method| xai_method_spellings(bare_method).iter().any(|spelling| spelling == method));
    match names_this.then(|| json::delete(record, "params")).flatten() {
        Some(inner) => inner,
        None => params,
    }
}

fn to_error_payload(value: &Value) -> AcpErrorPayload {
    if !matches!(value, Value::Object(_) | Value::Array(_)) {
        return AcpErrorPayload::new(ACP_ERROR_CODES.internal_error, json::string(value));
    }
    AcpErrorPayload {
        code: json::get_num(value, &["code"]).map_or(ACP_ERROR_CODES.internal_error, |code| code as i64),
        message: json::get_str(value, &["message"]).unwrap_or("unknown error").to_owned(),
        data: value.get("data").cloned(),
    }
}

/// Protocol logging **summarises payloads, never logs them raw** (§4.5): a warning about an unknown method must not copy a file's
/// contents into the host log.
fn summarise_payload(params: Option<&Value>) -> Option<Value> {
    Some(match params? {
        Value::String(text) => format!("<string len={}>", str16::len(text)).into(),
        Value::Array(list) => format!("<array len={}>", list.len()).into(),
        Value::Object(record) => record.iter().map(|(key, value)| (key.clone(), describe_value(value))).collect(),
        scalar => scalar.clone(),
    })
}

fn describe_value(value: &Value) -> String {
    match value {
        Value::Array(list) => format!("array({})", list.len()),
        Value::String(text) if str16::len(text) <= 40 => json::quote(text),
        Value::String(text) => format!("string({})", str16::len(text)),
        Value::Object(record) => format!("object({})", record.len()),
        scalar => json::string(scalar),
    }
}

#[cfg(test)]
#[path = "peer_test.rs"]
mod peer_test;
