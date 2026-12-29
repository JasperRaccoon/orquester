//! Port of apps/daemon/src/agent-host/session-tools/forwarder.ts
//!
//! The forwarder: one session-tool call, sent to the daemon's socket-only route (`daemon_routes_for_host::SESSION_TOOL_CALL`) and
//! answered with the `CallToolResult` the daemon's handler built.
//!
//! It never fails and never hangs on a dead daemon: a socket that refuses or vanishes (a deploy restarting the daemon) is the
//! agent-facing error result "Orquester is restarting; retry in a few seconds.". Cancelling the call (`signal`) drops the
//! connection, which the daemon's route turns into the handler's own abort. There is deliberately no response deadline: a wait tool
//! answers late, and its own bound is the tool's business.
use mcp_sdk::types::CallToolResult;
use orq_agent_host_support_1::agent_host::daemon_request::{DaemonAnswer, DaemonRequest, post_to_daemon};
use orq_agent_host_support_1::agent_host::host_protocol::{
    SessionToolCallRequest, SessionToolsManifest, SessionToolsManifestPurpose, SessionToolsManifestRequest, daemon_routes_for_host,
};
use orq_session_tools_1::session_tools::results::{cancelled_result, daemon_unavailable_result, error_result};
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, json, str16};
use serde_json::Value;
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

/// The `{code, message}` a daemon refusal carries, as text the agent can read.
fn refusal(status: u16, body: &Value) -> CallToolResult {
    if status == 503 {
        return daemon_unavailable_result();
    }
    // A route-miss from a daemon that predates the route, or a crash, carries neither: the defaults say enough.
    let code = json::get_str(body, &["code"]).unwrap_or(match status {
        404 => "THREAD_NOT_FOUND",
        401 => "UNAUTHORIZED",
        _ => "UNAVAILABLE",
    });
    match json::get_str(body, &["message"]) {
        Some(message) => error_result(code, message),
        None => error_result(code, &format!("The daemon refused the call (HTTP {status}).")),
    }
}

/// The result a daemon's answer carries.
fn result_of(answer: DaemonAnswer) -> CallToolResult {
    match answer {
        DaemonAnswer::Answer { status: 200, body } => {
            call_tool_result(body).unwrap_or_else(|| error_result("INTERNAL", "The daemon answered with no result."))
        }
        DaemonAnswer::Answer { status, body } => refusal(status, &body),
        DaemonAnswer::Aborted => cancelled_result(),
        DaemonAnswer::TooLarge => error_result("RESULT_TOO_LARGE", "The tool's result was too large to return."),
        DaemonAnswer::CutOff | DaemonAnswer::Timeout | DaemonAnswer::Unreachable { .. } => daemon_unavailable_result(),
    }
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

/// `POST` [`SESSION_TOOL_CALL`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOL_CALL)
/// with the host's bearer.
pub fn create_daemon_forwarder(options: DaemonForwarderOptions) -> ForwardSessionToolCall {
    Rc::new(move |call, signal| {
        let answer = post_to_daemon(DaemonRequest {
            socket_path: (options.socket_path)(),
            token: &options.token,
            path: daemon_routes_for_host::SESSION_TOOL_CALL,
            payload: &call,
            max_bytes: MAX_RESPONSE_BYTES,
            timeout_ms: None,
            signal: Some(&signal),
        });
        Box::pin(async move { result_of(answer.await) })
    })
}

// --- The manifest ---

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

/// A manifest from the daemon.
fn parse_manifest(value: &Value) -> Option<SessionToolsManifest> {
    let value = value.as_object()?;
    let strings = |key: &str| value.get(key)?.as_array()?.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
    let string = |key: &str| value.get(key)?.as_str();
    Some(SessionToolsManifest {
        tools: strings("tools")?,
        instructions: string("instructions")?.to_owned(),
        deny: strings("deny")?,
        seq: value.get("seq").and_then(json::num).filter(|seq| seq.is_finite()).map(|seq| seq as i64),
        epoch: string("epoch").filter(|epoch| str16::len(epoch) <= 128).map(str::to_owned),
    })
}

/// What a daemon's answer says; `current`: its socket is still the one the host names.
fn manifest_answer(answer: DaemonAnswer, current: impl FnOnce() -> bool) -> ManifestAnswer {
    let DaemonAnswer::Answer { status, body } = answer else { return ManifestAnswer::Unavailable };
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

/// `POST`
/// [`SESSION_TOOLS_MANIFEST`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOLS_MANIFEST)
/// with the host's bearer, given up on after `timeout_ms` (`None`: [`MANIFEST_TIMEOUT_MS`]).
pub fn create_daemon_manifest_client(options: DaemonForwarderOptions, timeout_ms: Option<i64>) -> FetchSessionToolsManifest {
    Rc::new(move |thread_id| {
        let socket_path = (options.socket_path)();
        let answer = post_to_daemon(DaemonRequest {
            socket_path: socket_path.clone(),
            token: &options.token,
            path: daemon_routes_for_host::SESSION_TOOLS_MANIFEST,
            payload: &SessionToolsManifestRequest {
                thread_id: thread_id.to_owned(),
                purpose: Some(SessionToolsManifestPurpose::Launch),
            },
            max_bytes: MAX_RESPONSE_BYTES,
            timeout_ms: Some(timeout_ms.unwrap_or(MANIFEST_TIMEOUT_MS)),
            signal: None,
        });
        let named = options.socket_path.clone();
        Box::pin(async move { manifest_answer(answer.await, || named() == socket_path) })
    })
}

#[cfg(test)]
#[path = "manifest_client_test.rs"]
mod manifest_client_test;
