//! Port of apps/daemon/src/agent-tools/service.ts
//!
//! Agent tools: the daemon's `agent-tools.json` (unified MCP design 2026-10-15 §9.6, §7.6): the approval grants. Every chat tool is on in every
//! chat; there are no toolset switches to store (an older build's are kept in the file verbatim and never read).
//!
//! The durability model of `saved_prompts.rs`:
//! - in-memory state mirrored to the file with an atomic tmp+rename write (0600); writes are SERIALIZED and each one serializes the state when it
//!   runs, so the last write carries the last state;
//! - a file this build cannot parse is MOVED ASIDE (`agent-tools.json.corrupt-<stamp>`) and the defaults apply, with NO grants (fail closed); a
//!   file that cannot be read, or a corrupt one that cannot be moved, makes the store read-only for this run (defaults, no grants, every mutation
//!   refused 503) so nothing is written over it;
//! - whatever the file holds that this build does not know is written back verbatim.
//!
//! Grants (§7.6, MUST 8): honoured only for `full-access`, non workflow-owned callers (`find_grant`), stamped `last_used_at` on use; a chat's
//! grants are deleted with its thread; a project grant whose project is missing is dropped only after REPEATED misses over time
//! ([`PROJECT_GRANT_PRUNE_MISSES`] checks spanning [`PROJECT_GRANT_PRUNE_AFTER_MS`], counted by `find_grant`), never on one transient miss, never
//! from a read route.
//!
//! Changes are announced on the bus (`agent-tools` / `agentTools.changed`).
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentToolsChangedPayload, AgentToolsErrorCode, AgentToolsResponse, GrantScope, ThreadAgentToolsResponse};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_config_3::config_pkg::agent_tools::{AgentToolGrantQuery, AgentToolGrantRecord, AgentToolsFile, create_default_agent_tools_file};
use orq_mcp_catalog_1::mcp::catalog::contract::WorkflowInGrant;
use rt::console::Logger;
use rt::{ErrorClass, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

rt::string_enum! {
    /// The store's refusals: the wire's [`AgentToolsErrorCode`]s (a person-only write is the routes' own).
    pub enum AgentToolsServiceErrorCode {
        GrantNotFound = "GRANT_NOT_FOUND",
        AgentToolsUnavailable = "AGENT_TOOLS_UNAVAILABLE",
    }
}
impl From<AgentToolsServiceErrorCode> for AgentToolsErrorCode {
    fn from(code: AgentToolsServiceErrorCode) -> Self {
        match code {
            AgentToolsServiceErrorCode::GrantNotFound => Self::GrantNotFound,
            AgentToolsServiceErrorCode::AgentToolsUnavailable => Self::AgentToolsUnavailable,
        }
    }
}

/// A refusal the routes answer verbatim: `status` with `{error: {code, message}}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolsError {
    /// 404 or 503.
    pub status: i64,
    pub code: AgentToolsServiceErrorCode,
    pub message: String,
}
impl AgentToolsError {
    pub fn new(status: i64, code: AgentToolsServiceErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for AgentToolsError {
    fn name(&self) -> Cow<'static, str> {
        "AgentToolsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// What the thread routes know of a chat (its agent and trait), resolved by the daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolsThreadInfo {
    pub agent: AgentAdapterId,
    pub project_path: String,
    pub workflow_owned: bool,
}

/// A grant to record when a card is approved with a grant choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAgentToolGrant {
    pub family: String,
    pub scope: GrantScope,
    /// The caller's project (canonical); "" with none.
    pub project_path: String,
    pub thread_id: String,
    pub target_project_path: Option<String>,
    pub workflow_id: Option<String>,
}

/// What [`AgentToolsService::new`] takes.
#[derive(Clone, Default)]
pub struct AgentToolsServiceOptions {
    /// `agent_tools_file(base_dir)`.
    pub file: String,
    /// Publish `agentTools.changed` on the `agent-tools` channel.
    pub publish: Option<Rc<dyn Fn(AgentToolsChangedPayload)>>,
    /// Whether a project still exists (project grants of a long-missing project are pruned). Default: yes.
    pub project_exists: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Default: `g_<uuid>`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// Only `warn` and `error` are used; `None`: nothing is logged.
    pub logger: Option<Rc<dyn Logger>>,
}

/// A project grant whose project is missing is pruned after this many `find_grant` misses…
pub const PROJECT_GRANT_PRUNE_MISSES: i64 = 3;
/// …spanning at least this long (a transient miss, such as an unmounted disk or a rename in flight, never prunes).
pub const PROJECT_GRANT_PRUNE_AFTER_MS: i64 = 60 * 60 * 1000;

/// A project grant seen with its project missing.
struct ProjectMiss {
    first_at: i64,
    count: i64,
}

/// The grants of `agent-tools.json`.
pub struct AgentToolsService {
    me: Weak<Self>,
    opts: AgentToolsServiceOptions,
    /// Replaced whole by each change, never mutated in place.
    state: RefCell<Rc<AgentToolsFile>>,
    /// Why the store is read-only this run, or `None`.
    blocked_reason: RefCell<Option<String>>,
    writes: RefCell<Promise<()>>,
    /// By grant id (memory only).
    project_misses: RefCell<IndexMap<String, ProjectMiss>>,
}

impl AgentToolsService {
    pub fn new(opts: AgentToolsServiceOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            state: RefCell::new(Rc::new(create_default_agent_tools_file())),
            blocked_reason: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            project_misses: RefCell::default(),
        })
    }

    // --- Load / persist ---

    /// Read the file. Missing: defaults (nothing written until the first change). Never fails.
    pub async fn load(&self) {
        todo!()
    }

    /// Wait for every queued write.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    /// The current state: a later change replaces it and leaves this one as it was.
    pub fn snapshot(&self) -> Rc<AgentToolsFile> {
        self.state.borrow().clone()
    }

    /// Whether mutations are refused this run.
    pub fn is_read_only(&self) -> bool {
        self.blocked_reason.borrow().is_some()
    }

    // --- Reads (Settings › Agent tools, the chat's Tools chip) ---

    /// `GET /api/agent-tools`: every grant, newest first. A read: never writes.
    pub fn settings_view(&self) -> AgentToolsResponse {
        todo!()
    }

    /// `GET agent_chat_routes::agent_tools(id)`.
    pub fn thread_view(&self, thread_id: &str, info: &AgentToolsThreadInfo) -> ThreadAgentToolsResponse {
        todo!()
    }

    // --- Grants (§7.6) ---

    /// The grant covering a gated call, or `None` (config `find_grant`); a hit is stamped `last_used_at`.
    pub fn find_grant(&self, query: &AgentToolGrantQuery) -> Option<AgentToolGrantRecord> {
        todo!()
    }

    /// Record a grant an approved card chose. A matching grant of the same chat (or project) is reused (a `workflows` chat grant gains the
    /// workflow id) rather than duplicated. Returns its id; a new grant takes `id` when given (from [`Self::planned_grant_id`]). Fails with an
    /// [`AgentToolsError`] 503 while the store is read-only.
    pub fn add_grant(&self, input: &NewAgentToolGrant, id: Option<&str>) -> Result<String> {
        todo!()
    }

    /// The id [`Self::add_grant`] would answer for `input` now (the equal grant's, or a fresh one to pass back to it) without recording anything:
    /// a card's grant is recorded only once its call passed the post-card gate re-run; the answer names it before that.
    pub fn planned_grant_id(&self, input: &NewAgentToolGrant) -> String {
        todo!()
    }

    /// Add `workflow_id` to the chat's `workflows` grant `grant_id` (§7.6), only when `grant_id` IS that chat's `workflows` chat grant in that
    /// project. Returns the grant id, or `None` (a no-op): there is no fallback to "the chat's grant" (ruling: approving once never widens a
    /// standing grant). Fails with an [`AgentToolsError`] 503 while the store is read-only.
    pub fn record_workflow_in_grant(&self, input: &WorkflowInGrant) -> Result<Option<String>> {
        todo!()
    }

    /// The chat's `workflows` chat grant in that project, or `None`.
    pub fn chat_workflow_grant(&self, thread_id: &str, project_path: &str) -> Option<AgentToolGrantRecord> {
        todo!()
    }

    /// `DELETE /api/agent-tools/grants/:id`: effective for the next call. Fails with an [`AgentToolsError`]: 404 for no such grant, 503 read-only.
    pub fn revoke_grant(&self, grant_id: &str) -> Result<()> {
        todo!()
    }

    /// `DELETE /api/agent-tools/grants[?threadId=]`: every grant, or one chat's. Returns how many. Fails with an [`AgentToolsError`] 503 while the
    /// store is read-only.
    pub fn revoke_grants(&self, thread_id: Option<&str>) -> Result<i64> {
        todo!()
    }

    /// A chat's grants and its project's project grants, newest first.
    pub fn grants_for(&self, thread_id: &str, project_path: &str) -> Vec<AgentToolGrantRecord> {
        todo!()
    }

    /// The chat is gone (its tab closed): its chat grants (and its rows of an older build's legacy keys) go with it. A no-op while read-only.
    pub fn remove_thread(&self, thread_id: &str) {
        todo!()
    }
}
