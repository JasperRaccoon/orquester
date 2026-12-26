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
use super::errors::AcpTransportClosedError;
use indexmap::{IndexMap, IndexSet};
use rt::abort::AbortSignal;
use rt::time::Timer;
use rt::{Deferred, LocalBoxFuture, Promise, Result};
use serde_json::Value;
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
    closed_reason: RefCell<Option<AcpTransportClosedError>>,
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
        todo!()
    }

    /// Send a notification. Fire and forget: the protocol defines no reply. Nothing once closed.
    pub fn notify(&self, method: &str, params: Option<Value>) {
        todo!()
    }

    /// Serve an exactly-named method the agent may call on us. The last handler of a name wins. The handler is called, and runs to
    /// its first pending await, inside [`handle_line`](Self::handle_line).
    pub fn on_request<F>(&self, method: &str, handler: impl Fn(Value, AcpRequestContext) -> F + 'static)
    where
        F: Future<Output = Result<Option<Value>>> + 'static,
    {
        todo!()
    }

    /// Observe an exactly-named notification the agent sends us. The last handler of a name wins.
    pub fn on_notification(&self, method: &str, handler: impl Fn(Value) -> Result<()> + 'static) {
        todo!()
    }

    /// Register an `x.ai/*` extension, by its bare name, under BOTH legal spellings, unwrapping the `{method, params}` envelope T3
    /// unwraps defensively. 1.0.34 never sent the wrapped form, so nothing may *depend* on it.
    pub fn register_extension<F>(&self, bare_method: &str, handler: impl Fn(Value, AcpRequestContext) -> F + 'static)
    where
        F: Future<Output = Result<Option<Value>>> + 'static,
    {
        todo!()
    }

    /// The notification half of [`register_extension`](Self::register_extension).
    pub fn register_extension_notification(&self, bare_method: &str, handler: impl Fn(Value) -> Result<()> + 'static) {
        todo!()
    }

    /// Feed one NDJSON line from the agent. Never fails; what is wrong with it is a warning.
    pub fn handle_line(self: &Rc<Self>, line: &str) {
        todo!()
    }

    /// The transport is gone. Every in-flight request is failed exactly once and every later send fails fast (§3.1: "a dead child
    /// never leaves a running turn"). Idempotent.
    pub fn close(&self, reason: &str, detail: Option<&str>) {
        todo!()
    }
}
