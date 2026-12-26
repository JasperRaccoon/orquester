//! Port of apps/daemon/src/agent-tools/approval-port.ts
//!
//! The [`ApprovalPort`] the catalog executor asks for cards and grants (unified MCP design 2026-10-15 §3.2, §7). It joins the card registry
//! (`agent_chat/tool_approvals.rs`) and the agent-tools store (`service.rs`):
//!
//! - `request(card, signal)` opens the card and waits. An approval with a grant choice is accepted only for a caller that is `full-access` and not
//!   workflow-owned at ANSWER time (the choice re-validated against the card's `grant_options`); the grant itself is recorded only when the
//!   executor calls the outcome's `commit_grant`, after the call passed the post-card gate re-run, re-checking Full access then too.
//! - `find_grant(query)` answers from `agent-tools.json` (`last_used_at` stamped).
//! - `record_workflow_in_grant(…)` adds a created workflow to the chat's `workflows` grant.
//!
//! **Defence in depth.** The executor's gate decides card / deny / allow; this port re-checks what it can know itself, reading the caller's tab and
//! thread: a workflow-owned caller never gets a card (`ADMIN_NOT_AVAILABLE` for Admin, `PERMISSION_DENIED` otherwise) or a grant; grant options are
//! narrowed to what `grant_options_for` allows for the caller's CURRENT mode. Older builds' `toolset` cards are never opened: every chat tool is on
//! in every chat.
use super::service::{AgentToolsService, AgentToolsThreadInfo};
use async_trait::async_trait;
use orq_agent_chat_2::agent_chat::tool_approvals::{ToolApprovalClock, ToolApprovalRegistry};
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, ThreadLineage};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_7::mcp::executor::ExecutorPorts;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ApprovalPort, ApprovalRequest, Grant, GrantQuery, WorkflowInGrant};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::rc::Rc;

/// What the port knows of a caller now, read by the daemon (never from the card).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerTraits {
    /// The chat's permission mode now; `None` when it could not be read (no grant then: fail closed).
    pub runtime_mode: Option<RuntimeMode>,
    pub workflow_owned: bool,
}

/// `(thread_id)`: the caller's traits now, or `None` when it is no longer an open chat.
pub type CallerTraitsFn = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Option<CallerTraits>>>;

/// What [`AgentToolsApprovalPort::new`] takes.
#[derive(Clone)]
pub struct ApprovalPortDeps {
    pub registry: Rc<ToolApprovalRegistry>,
    pub tools: Rc<AgentToolsService>,
    pub caller_traits: CallerTraitsFn,
    /// Cheap, synchronous: whether the chat or a lineage ancestor is owned by a workflow (§5.4).
    pub workflow_owned: Rc<dyn Fn(&str) -> bool>,
}

/// The daemon's [`ApprovalPort`]. Its hooks and outcomes outlive a call by cloning `deps`, never by holding the port.
pub struct AgentToolsApprovalPort {
    deps: ApprovalPortDeps,
}

impl AgentToolsApprovalPort {
    pub fn new(deps: ApprovalPortDeps) -> Rc<Self> {
        Rc::new(Self { deps })
    }
}

#[async_trait(?Send)]
impl ApprovalPort for AgentToolsApprovalPort {
    /// `None` for a workflow-owned caller, else the store's `find_grant`.
    async fn find_grant(&self, query: &GrantQuery) -> Result<Option<Grant>> {
        todo!()
    }

    /// Opens the card and waits for its end; a `ToolError` when it may not open.
    async fn request(&self, card: ApprovalRequest, signal: AbortSignal) -> Result<ApprovalOutcome> {
        todo!()
    }

    /// Adds the created workflow's id to the chat's `workflows` grant named by `grant_id`: the one the approval created (`grant: "chat"`) or the
    /// one the card said the create would join. Without `grant_id` nothing joins (ruling: approving once never widens a grant).
    async fn record_workflow_in_grant(&self, input: WorkflowInGrant) -> Result<()> {
        todo!()
    }
}

// --- Traits from the daemon's own state ---

/// The tab fields the trait reader needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabLike {
    pub owner: Option<SessionOwner>,
    pub lineage: Option<ThreadLineage>,
}
impl From<&SessionSummary> for TabLike {
    fn from(tab: &SessionSummary) -> Self {
        Self { owner: tab.owner.clone(), lineage: tab.lineage.clone() }
    }
}

/// Whether `thread_id`'s tab, or any ancestor's along its lineage, is owned by a workflow (§5.4). Walks the open tabs; a cycle or a missing
/// ancestor ends the walk. The executor's gate (`mcp/gate/scope.rs`) is authoritative: this is the port's own second look.
pub fn workflow_owned_from_tabs(thread_id: &str, tab: impl Fn(&str) -> Option<TabLike>) -> bool {
    todo!()
}

/// What [`caller_traits_from_daemon`] reads.
#[derive(Clone)]
pub struct CallerTraitsDeps {
    pub tab: Rc<dyn Fn(&str) -> Option<TabLike>>,
    /// The daemon's in-process API; `None` while it does not exist yet.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
}

/// The trait reader the daemon wires: the tab (does it exist, its owner and lineage) and the thread's permission mode from its head, read through
/// the daemon's own API. A failed read leaves the mode unknown (`None`: no grant is offered or made).
pub fn caller_traits_from_daemon(deps: CallerTraitsDeps) -> CallerTraitsFn {
    todo!()
}

// --- The runtime the daemon wires ---

/// An open chat tab as [`AgentToolsRuntimeDeps::tab`] answers it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentToolsTab {
    pub tab: TabLike,
    pub project_path: String,
}
impl From<&SessionSummary> for AgentToolsTab {
    fn from(tab: &SessionSummary) -> Self {
        Self { tab: tab.into(), project_path: tab.project_path.clone() }
    }
}

/// What [`create_agent_tools_runtime`] takes.
#[derive(Clone)]
pub struct AgentToolsRuntimeDeps {
    /// The appdir (`paths.base_dir`).
    pub base_dir: String,
    /// `(channel, type, payload)`.
    pub publish: Rc<dyn Fn(&str, &str, Value)>,
    /// A chat's pending cards changed (its attention follows).
    pub on_approvals_changed: Rc<dyn Fn(&str)>,
    pub tab: Rc<dyn Fn(&str) -> Option<AgentToolsTab>>,
    /// The chat's agent adapter id, or `None`.
    pub agent_of: Rc<dyn Fn(&str) -> Option<String>>,
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// Default: every project exists.
    pub project_exists: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Default: the console.
    pub logger: Option<Rc<dyn Logger>>,
    /// Tests: the card clock.
    pub clock: Option<Rc<dyn ToolApprovalClock>>,
    /// Tests: the card timeout.
    pub timeout_ms: Option<i64>,
}

/// The cards, the store and the port, built together ([`create_agent_tools_runtime`]).
pub struct AgentToolsRuntime {
    pub tools: Rc<AgentToolsService>,
    pub approvals: Rc<ToolApprovalRegistry>,
    /// The executor's [`ApprovalPort`].
    pub port: Rc<AgentToolsApprovalPort>,
    deps: AgentToolsRuntimeDeps,
    logger: Rc<dyn Logger>,
}

impl AgentToolsRuntime {
    /// Whether `id` is an open chat tab.
    pub fn is_chat_session(&self, id: &str) -> bool {
        (self.deps.tab)(id).is_some()
    }

    /// A chat's agent, project (its CANONICAL root, as grants record it) and workflow-owned trait, or `None` when it is not an open chat.
    pub fn thread_info(&self, id: &str) -> Option<AgentToolsThreadInfo> {
        todo!()
    }

    /// Boot: read `agent-tools.json`, resolve cards left open by a previous run as `cancelled`.
    pub async fn load(&self) {
        todo!()
    }

    /// A chat tab closed: its pending cards are cancelled, its chat grants deleted.
    pub fn thread_closed(&self, thread_id: &str) {
        todo!()
    }

    /// Shutdown: pending cards cancelled, queued writes flushed.
    pub async fn shutdown(&self) {
        todo!()
    }
}

/// The runtime over the appdir's `agent-tools.json` and card journal.
pub fn create_agent_tools_runtime(deps: AgentToolsRuntimeDeps) -> Rc<AgentToolsRuntime> {
    todo!()
}

/// Point the catalog executor (both transports) at this runtime: cards and grants through its port. Returns the disconnect, called at shutdown
/// BEFORE the runtime stops: from then on no card opens and no grant is honoured (the executor refuses `PERMISSION_DENIED`) while the transports
/// still serve. The port is cleared only while it is still this runtime's.
pub fn connect_executor(runtime: &AgentToolsRuntime, ports: &Rc<ExecutorPorts>) -> Box<dyn Fn()> {
    todo!()
}

/// A project root as grants record it: realpath, else the resolved path; "" stays "".
pub fn canonical_project_path(path: &str) -> String {
    todo!()
}
