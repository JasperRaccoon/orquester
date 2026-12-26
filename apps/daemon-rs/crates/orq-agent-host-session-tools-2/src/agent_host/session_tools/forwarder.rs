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
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolCallRequest, SessionToolsManifest};
use rt::LocalBoxFuture;
use rt::abort::AbortSignal;
use std::rc::Rc;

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

/// `POST` [`SESSION_TOOL_CALL`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOL_CALL)
/// with the host's bearer.
pub fn create_daemon_forwarder(options: DaemonForwarderOptions) -> ForwardSessionToolCall {
    todo!()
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

/// `POST`
/// [`SESSION_TOOLS_MANIFEST`](orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host::SESSION_TOOLS_MANIFEST)
/// with the host's bearer, given up on after `timeout_ms` (`None`: [`MANIFEST_TIMEOUT_MS`]).
pub fn create_daemon_manifest_client(options: DaemonForwarderOptions, timeout_ms: Option<i64>) -> FetchSessionToolsManifest {
    todo!()
}
