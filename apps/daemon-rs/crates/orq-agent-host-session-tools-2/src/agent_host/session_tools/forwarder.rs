//! Port of apps/daemon/src/agent-host/session-tools/forwarder.ts
//!
//! The forwarder: one session-tool call, sent to the daemon's socket-only route (`daemon_routes_for_host::SESSION_TOOL_CALL`) and
//! answered with the `CallToolResult` the daemon's handler built (design §1.1).
//!
//! It never fails and never hangs on a dead daemon: a socket that refuses or vanishes (a deploy restarting the daemon) is the
//! agent-facing error result "Orquester is restarting; retry in a few seconds.". Cancelling the call (`signal`) drops the
//! connection, which the daemon's route turns into the handler's own abort. There is deliberately no response deadline: a wait tool
//! answers late, and its own bound is the tool's business.
use mcp_sdk::types::CallToolResult;
use orq_agent_host_support_1::agent_host::host_protocol::{
    SessionToolCallRequest, SessionToolsManifest, SessionToolsManifestPurpose, SessionToolsManifestRequest, agent_host_auth_value,
    daemon_routes_for_host,
};
use orq_session_tools_1::session_tools::results::{cancelled_result, daemon_unavailable_result, error_result};
use rt::abort::AbortSignal;
use rt::http::{self, AgentChoice, ClientRequest, HttpHeaders, IncomingMessage, RequestOptions};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, LocalBoxFuture, Promise, buffer, json, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The most of a daemon answer read back: room for an image result.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// How the daemon is reached.
#[derive(Clone)]
pub struct DaemonForwarderOptions {
    /// The daemon's unix socket, read per call.
    pub socket_path: Rc<dyn Fn() -> String>,
    /// The agent host's own token: the daemon checks it.
    pub token: String,
}

/// Sends one call to the daemon.
pub type ForwardSessionToolCall = Rc<dyn Fn(SessionToolCallRequest, AbortSignal) -> LocalBoxFuture<'static, CallToolResult>>;

/// `POST route` on the daemon's socket with the host's bearer; nothing is sent before `end_with(payload)`. Fails for options Node throws
/// at.
fn post(socket_path: String, token: &str, route: &str, payload: &str) -> rt::Result<ClientRequest> {
    http::request(RequestOptions {
        socket_path: Some(socket_path),
        // No keep-alive pool: a socket pooled from a daemon that has since restarted would fail the next call as "restarting" for
        // nothing.
        agent: AgentChoice::New,
        path: Some(route.to_owned()),
        method: Some("POST".to_owned()),
        headers: HttpHeaders::from([
            ("host", "daemon.localhost".to_owned()),
            ("authorization", agent_host_auth_value(token)),
            ("content-type", "application/json".to_owned()),
            ("content-length", payload.len().to_string()),
        ])
        .into(),
        ..Default::default()
    })
}

/// How the reading of an answer's body ended.
enum BodyEnd {
    /// The whole body, as text.
    Text(String),
    /// Over [`MAX_RESPONSE_BYTES`]; the response was destroyed.
    TooLarge,
    /// The response failed.
    Failed,
}

/// Reads `response` to its end. `done` may hear of more than one end: the first counts.
fn read_body(response: &IncomingMessage, done: impl Fn(BodyEnd) + 'static) {
    let done = Rc::new(done);
    let body: Rc<RefCell<Vec<u8>>> = Rc::default();
    let received = Cell::new(0);
    let (into, large, res) = (body.clone(), done.clone(), response.downgrade());
    response.on_data(move |chunk| {
        received.set(received.get() + chunk.len());
        if received.get() > MAX_RESPONSE_BYTES {
            if let Some(res) = res.upgrade() {
                res.destroy();
            }
            large(BodyEnd::TooLarge);
            return;
        }
        into.borrow_mut().extend_from_slice(chunk);
    });
    let failed = done.clone();
    response.on_error(move |_| failed(BodyEnd::Failed));
    response.on_end(move || done(BodyEnd::Text(buffer::into_utf8(body.take()))));
}

/// The `{code, message}` a daemon refusal carries, as text the agent can read.
fn refusal(status: u16, body: &str) -> CallToolResult {
    if status == 503 {
        return daemon_unavailable_result();
    }
    // A route-miss from a daemon that predates the route, or a crash: the defaults say enough.
    let parsed = json::parse(body).unwrap_or(Value::Null);
    let code = json::get_str(&parsed, &["code"]).unwrap_or(match status {
        404 => "THREAD_NOT_FOUND",
        401 => "UNAUTHORIZED",
        _ => "UNAVAILABLE",
    });
    match json::get_str(&parsed, &["message"]) {
        Some(message) => error_result(code, message),
        None => error_result(code, &format!("The daemon refused the call (HTTP {status}).")),
    }
}

/// The result a daemon's answer carries.
fn result_of(status: u16, body: &str) -> CallToolResult {
    if status != 200 {
        return refusal(status, body);
    }
    json::parse(body)
        .ok()
        .and_then(call_tool_result)
        .unwrap_or_else(|| error_result("INTERNAL", "The daemon answered with no result."))
}

/// A `CallToolResult`: any object with a `content` array. TS only casts it, so an odd field or block costs itself, never the result.
fn call_tool_result(mut parsed: Value) -> Option<CallToolResult> {
    let fields = parsed.as_object_mut()?;
    let blocks = std::mem::take(fields.get_mut("content")?.as_array_mut()?);
    fields.retain(|key, value| match key.as_str() {
        "_meta" | "structuredContent" => value.is_object(),
        "isError" => value.is_boolean(),
        _ => true,
    });
    let content = blocks.into_iter().filter_map(|block| json::from_value(block).ok()).collect();
    Some(CallToolResult { content, ..json::from_value(parsed).ok()? })
}

/// Sends the call now.
fn forward(options: &DaemonForwarderOptions, call: &SessionToolCallRequest, signal: AbortSignal) -> Promise<CallToolResult> {
    if signal.aborted() {
        return Promise::resolved(cancelled_result());
    }
    let payload = json::stringify(call);
    let Ok(request) = post((options.socket_path)(), &options.token, daemon_routes_for_host::SESSION_TOOL_CALL, &payload) else {
        return Promise::resolved(daemon_unavailable_result());
    };
    let answer = Deferred::new();
    let listener: Rc<Cell<Option<u64>>> = Rc::default();
    let settle: Rc<dyn Fn(CallToolResult)> = Rc::new({
        let (answer, listener, signal) = (answer.clone(), listener.clone(), signal.clone());
        move |result| {
            if answer.resolve(result)
                && let Some(id) = listener.take()
            {
                signal.off(id);
            }
        }
    });
    let answered = settle.clone();
    request.on_response(move |response| {
        let (settle, status) = (answered.clone(), response.status_code());
        read_body(response, move |end| {
            settle(match end {
                BodyEnd::Text(body) => result_of(status, &body),
                BodyEnd::TooLarge => error_result("RESULT_TOO_LARGE", "The tool's result was too large to return."),
                BodyEnd::Failed => daemon_unavailable_result(),
            });
        });
    });
    listener.set(Some(signal.on_abort({
        let (settle, request) = (settle.clone(), request.clone());
        move |_| {
            request.destroy();
            settle(cancelled_result());
        }
    })));
    // ECONNREFUSED / ENOENT (no daemon), ECONNRESET / socket hang up (it died mid-call): all the same to the agent.
    request.on_error(move |_| settle(if signal.aborted() { cancelled_result() } else { daemon_unavailable_result() }));
    request.end_with(payload);
    answer.promise()
}

/// `POST` [`SESSION_TOOL_CALL`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOL_CALL)
/// with the host's bearer.
pub fn create_daemon_forwarder(options: DaemonForwarderOptions) -> ForwardSessionToolCall {
    Rc::new(move |call, signal| Box::pin(forward(&options, &call, signal)))
}

// --- The manifest (unified MCP design 2026-10-15 §9.4) ---

/// What the daemon said about a thread's manifest.
#[derive(Clone, Debug, PartialEq)]
pub enum ManifestAnswer {
    Manifest {
        manifest: SessionToolsManifest,
        /// `false`: the socket it came from is no longer the one the host names now (the daemon moved during the read). Usable, but
        /// its epoch is not taken as the live one. TS leaves the field out when it is current.
        current: bool,
    },
    /// A daemon from before the manifest route (its route-miss 404): advertise the legacy definitions.
    Legacy,
    /// The daemon has no chat tab for the thread.
    NoThread,
    /// Down, restarting, refusing, or an unreadable answer.
    Unavailable,
}

impl From<SessionToolsManifest> for ManifestAnswer {
    /// `{ kind: "manifest", manifest }`: from the daemon the host's socket names now.
    fn from(manifest: SessionToolsManifest) -> Self {
        Self::Manifest { manifest, current: true }
    }
}

/// Asks for the manifest of the thread with that id. Never fails.
pub type FetchSessionToolsManifest = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, ManifestAnswer>>;

/// The longest a session start waits for its manifest before it uses the fallback set.
pub const MANIFEST_TIMEOUT_MS: i64 = 10_000;

/// A manifest from the daemon; an older daemon's legacy `toolsets` field is kept as it came (and ignored).
fn parse_manifest(value: &Value) -> Option<SessionToolsManifest> {
    let value = value.as_object()?;
    let strings = |key: &str| value.get(key)?.as_array()?.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
    let string = |key: &str| value.get(key)?.as_str();
    Some(SessionToolsManifest {
        tools: strings("tools")?,
        instructions: string("instructions")?.to_owned(),
        deny: strings("deny")?,
        toolsets: strings("toolsets"),
        seq: value.get("seq").and_then(json::num).filter(|seq| seq.is_finite()).map(|seq| seq as i64),
        epoch: string("epoch").filter(|epoch| str16::len(epoch) <= 128).map(str::to_owned),
    })
}

/// What a daemon's answer says; `current`: its socket is still the one the host names.
fn manifest_answer(status: u16, body: &str, current: impl FnOnce() -> bool) -> ManifestAnswer {
    let body = json::parse(body).unwrap_or(Value::Null);
    match status {
        // Our own refusal names the code; anything else is a daemon without the route.
        404 if json::get_str(&body, &["code"]) == Some("THREAD_NOT_FOUND") => ManifestAnswer::NoThread,
        404 => ManifestAnswer::Legacy,
        200 => match parse_manifest(&body) {
            Some(manifest) => ManifestAnswer::Manifest { manifest, current: current() },
            None => ManifestAnswer::Unavailable,
        },
        _ => ManifestAnswer::Unavailable,
    }
}

/// Asks for the manifest now.
fn ask_manifest(options: &DaemonForwarderOptions, timeout_ms: i64, thread_id: &str) -> Promise<ManifestAnswer> {
    let payload = json::stringify(&SessionToolsManifestRequest {
        thread_id: thread_id.to_owned(),
        purpose: Some(SessionToolsManifestPurpose::Launch),
    });
    let socket_path = (options.socket_path)();
    let Ok(request) = post(socket_path.clone(), &options.token, daemon_routes_for_host::SESSION_TOOLS_MANIFEST, &payload) else {
        return Promise::resolved(ManifestAnswer::Unavailable);
    };
    let answer = Deferred::new();
    let timer: Rc<RefCell<Option<Timer>>> = Rc::default();
    let settle: Rc<dyn Fn(ManifestAnswer)> = Rc::new({
        let (answer, timer) = (answer.clone(), timer.clone());
        move |result| {
            if answer.resolve(result)
                && let Some(timer) = timer.take()
            {
                timer.clear();
            }
        }
    });
    let (answered, named) = (settle.clone(), options.socket_path.clone());
    request.on_response(move |response| {
        let (settle, named, socket_path, status) = (answered.clone(), named.clone(), socket_path.clone(), response.status_code());
        read_body(response, move |end| {
            settle(match end {
                BodyEnd::Text(body) => manifest_answer(status, &body, || named() == socket_path),
                BodyEnd::TooLarge | BodyEnd::Failed => ManifestAnswer::Unavailable,
            });
        });
    });
    let (expired, late) = (settle.clone(), request.clone());
    let deadline = set_timeout(timeout_ms, move || {
        late.destroy();
        expired(ManifestAnswer::Unavailable);
    });
    timer.replace(Some(deadline.unref()));
    request.on_error(move |_| settle(ManifestAnswer::Unavailable));
    request.end_with(payload);
    answer.promise()
}

/// `POST`
/// [`SESSION_TOOLS_MANIFEST`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOLS_MANIFEST)
/// with the host's bearer, given up on after `timeout_ms` (`None`: [`MANIFEST_TIMEOUT_MS`]).
pub fn create_daemon_manifest_client(options: DaemonForwarderOptions, timeout_ms: Option<i64>) -> FetchSessionToolsManifest {
    Rc::new(move |thread_id| Box::pin(ask_manifest(&options, timeout_ms.unwrap_or(MANIFEST_TIMEOUT_MS), thread_id)))
}

#[cfg(test)]
#[path = "manifest_client_test.rs"]
mod manifest_client_test;
