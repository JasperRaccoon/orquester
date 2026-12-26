//! Port of apps/daemon/src/session-tools/route.ts
//!
//! Session tools: the daemon's socket-only route (design §1.1), `POST /api/agent-host/session-tools/call`: the in-chat transport of the unified
//! catalog (design 2026-10-15 §3.3). Every call runs through THE executor (`mcp/executor.rs`) over the catalog's chat tools, as a `Thread` caller
//! built here from the thread's own tab and head: its title, permission mode, whether its running turn plans, the workflow-owned trait (owner +
//! lineage walk) and the exchange (`caused_by` of its running turn). Never from the arguments.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP. The socket is trusted local control, yet a call acts as a thread, so the route also
//! requires the agent host's own bearer (the 0600 `agent-host.token` the daemon already authenticates to the host with): only the host, which
//! resolved the thread from a credential the provider could not forge, may say which thread is calling. Everything else in the handler's context
//! (project, cwd, provider) is read from the thread's own tab record here, never from the request's tool arguments.
use fastify::Fastify;
use orq_api_5::api_pkg::BoxPathMap;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalPort, NowFn, ThreadCaller};
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::{Promise, Result};
use std::rc::Rc;

/// 16 MiB, as the external `/mcp` route: room for an inline page or image argument.
const SESSION_TOOL_BODY_LIMIT: i64 = 16 * 1024 * 1024;

/// What the route derives about a thread from the daemon's own records.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionToolThread {
    pub project_path: String,
    pub cwd: String,
    /// The path map of the box its CLI runs in, when that box's is not identity (a Windows project box).
    pub box_paths: Option<BoxPathMap>,
    /// The project box its CLI runs in, when it runs in one.
    pub project_box_id: Option<String>,
    pub agent_id: AgentAdapterId,
    /// The tab's `owner.kind`, when it has one (`"workflow"`, `"knowledge-indexer"`, …).
    pub owner_kind: Option<String>,
}
impl SessionToolThread {
    /// `{ projectPath, cwd, agentId }`: a thread on the host, owned by nobody.
    pub fn new(project_path: impl Into<String>, cwd: impl Into<String>, agent_id: AgentAdapterId) -> Self {
        Self { project_path: project_path.into(), cwd: cwd.into(), box_paths: None, project_box_id: None, agent_id, owner_kind: None }
    }
}

/// What [`register_session_tools_route`] needs.
#[derive(Clone)]
pub struct SessionToolRouteDeps {
    /// `(authorization)`: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    /// The thread's chat tab, or `None` when the daemon has none (a closed or unknown thread).
    pub resolve_thread: Rc<dyn Fn(&str) -> Option<SessionToolThread>>,
    /// The daemon's in-process API for handlers; `None` while it does not exist yet.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// The chat tools by name (default: the catalog's `chat` audience, then the legacy aliases, spec §14.1).
    pub lookup: Option<Rc<dyn Fn(&str) -> Option<AnyOrquesterTool>>>,
    /// Cards and grants. `None`: the daemon's wiring (`executor_ports`); `Some(None)` (TS `null`): every card is refused.
    pub approvals: Option<Option<Rc<dyn ApprovalPort>>>,
    /// The daemon's secret requests (`request_secret`); absent where none is wired.
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<NowFn>,
}
impl SessionToolRouteDeps {
    /// Only what is required; the defaults for the rest.
    pub fn new(
        authorize_host: impl Fn(Option<&str>) -> bool + 'static,
        resolve_thread: impl Fn(&str) -> Option<SessionToolThread> + 'static,
        api: impl Fn() -> Option<Rc<dyn DaemonApi>> + 'static,
    ) -> Self {
        Self {
            authorize_host: Rc::new(authorize_host),
            resolve_thread: Rc::new(resolve_thread),
            api: Rc::new(api),
            lookup: None,
            approvals: None,
            secret_requests: None,
            now: None,
        }
    }
}

/// The calling chat as the gate judges it, read NOW from its tab and its head (§3.2 `ToolCaller`): the project canonical when it is one, else "" (no
/// own project: every target is "other"; the contract's `project_path`). Fails with a `ToolError` `THREAD_NOT_FOUND` when no tab has the thread, or
/// with the read's own error.
pub async fn build_thread_caller(
    api: &dyn DaemonApi,
    thread_id: &str,
    thread: &SessionToolThread,
    call_id: &str,
    delivered: Option<Promise<bool>>,
) -> Result<ThreadCaller> {
    todo!()
}

/// `POST daemon_routes_for_host::SESSION_TOOL_CALL`, on the unix-socket app alone.
pub fn register_session_tools_route(app: &Fastify, deps: SessionToolRouteDeps) {
    todo!()
}
