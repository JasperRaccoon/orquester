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
use super::service::{AgentToolsService, AgentToolsServiceOptions, AgentToolsThreadInfo, NewAgentToolGrant};
use async_trait::async_trait;
use orq_agent_chat_2::agent_chat::tool_approvals::{
    ToolApprovalAnswerRefusal, ToolApprovalClock, ToolApprovalCommit, ToolApprovalHooks, ToolApprovalOpenInput, ToolApprovalRegistry,
    ToolApprovalRegistryOptions,
};
use orq_api_5::api_pkg::{
    AGENT_TOOLS_CHANGED_EVENT, AGENT_TOOLS_CHANNEL, AgentAdapterId, ApprovalFamily, ApprovalKind, ApprovalPreviewSection, ApprovalPreviewWarningLevel,
    GrantOptionsInput, GrantScope, SessionOwner, SessionSummary, grant_options_for,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeMode, TOOL_APPROVAL_EVENT_TYPE, ThreadLineage, ToolApprovalAnswer, ToolApprovalErrorCode, agent_chat_routes,
};
use orq_config_3::config_pkg::{agent_tool_approvals_journal_file, agent_tools_file};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_7::mcp::executor::ExecutorPorts;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    ApprovalOutcome, ApprovalPort, ApprovalRequest, CommitGrant, CommittedGrant, Grant, GrantQuery, WorkflowInGrant,
};
use rt::abort::AbortSignal;
use rt::console::{self, Logger};
use rt::path::resolve;
use rt::{LocalBoxFuture, Promise, Result, fs, json};
use serde_json::Value;
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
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

/// The notice a `create_workflow` card carries when the new workflow will join the chat's grant.
const WORKFLOW_GRANT_NOTICE: &str = "This chat's 'Allow workflows' grant will cover the new workflow: its later changes, runs and deletion from this chat won't ask again until you revoke the grant.";

const READ_ONLY_GRANT: &str = "Agent tool settings are read-only until agent-tools.json is fixed and Orquester restarts, so the grant cannot be saved. Approve without a grant, or deny.";

/// A grant the user chose, planned at answer time and recorded by the outcome's `commit_grant`.
#[derive(Clone)]
struct PlannedGrant {
    input: NewAgentToolGrant,
    id: String,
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

impl ApprovalPortDeps {
    fn open(&self, card: ApprovalRequest, signal: AbortSignal, traits: CallerTraits) -> LocalBoxFuture<'static, Result<ApprovalOutcome>> {
        let grant_options = self.allowed_grant_options(&card, &traits);
        // A create in a chat that holds a `workflows` grant: the new workflow joins it (§7.6, ruling), and the card says so. Re-decided with the
        // caller's traits when the answer arrives.
        let joinable = self.joinable_workflow_grant(&card, &grant_options);
        let notice = joinable.then(|| ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: WORKFLOW_GRANT_NOTICE.into() });
        let sections = notice.into_iter().chain(card.sections.iter().cloned()).collect();
        let card = Rc::new(card);
        // The grant an approved create joins, decided at answer time (`None`: none).
        let join_grant_id: Rc<RefCell<Option<String>>> = Rc::default();
        let chosen: Rc<RefCell<Option<PlannedGrant>>> = Rc::default();
        let input = ToolApprovalOpenInput {
            thread_id: card.thread_id.clone(),
            tool: card.tool.clone(),
            kind: card.kind,
            family: card.family,
            title: card.title.clone(),
            scope: card.scope.clone(),
            reason: card.reason.clone(),
            sections,
            secret_fields: card.secret_fields.clone(),
            grant_options,
            remember_option: card.remember_option.clone(),
        };
        let prepare_approval = {
            let (deps, card, join_grant_id) = (self.clone(), card.clone(), join_grant_id.clone());
            Rc::new(move |answer: ToolApprovalAnswer| -> LocalBoxFuture<'static, Result<()>> {
                let (deps, card, join_grant_id) = (deps.clone(), card.clone(), join_grant_id.clone());
                Box::pin(async move { deps.prepare(&card, &answer, joinable, &join_grant_id).await })
            })
        };
        let commit_approval = {
            let (deps, card, chosen) = (self.clone(), card.clone(), chosen.clone());
            Rc::new(move |answer: &ToolApprovalAnswer| -> Result<ToolApprovalCommit> {
                let (result, plan) = deps.commit(&card, answer, join_grant_id.borrow().clone());
                chosen.replace(plan);
                Ok(result)
            })
        };
        let hooks = ToolApprovalHooks {
            delivered: card.delivered.clone(),
            prepare_approval: Some(prepare_approval),
            commit_approval: Some(commit_approval),
            on_denied: None,
        };
        let outcome = self.registry.open(input, signal, hooks);
        let deps = self.clone();
        Box::pin(async move {
            let settled = outcome.await?;
            let plan = chosen.take();
            let (ApprovalOutcome::Approved(mut approved), Some(plan)) = (settled.clone(), plan) else { return Ok(settled) };
            let once: OnceCell<Promise<Option<CommittedGrant>>> = OnceCell::new();
            approved.commit_grant = Some(CommitGrant::new(move || {
                let committed = once.get_or_init(|| {
                    let (deps, thread_id, plan) = (deps.clone(), card.thread_id.clone(), plan.clone());
                    rt::spawn(async move { deps.commit_grant(&thread_id, plan).await })
                });
                let committed = committed.clone();
                async move { Ok(committed.await) }
            }));
            Ok(ApprovalOutcome::Approved(approved))
        })
    }

    /// The `prepare_approval` hook: whether the answer's grant may still be made, or which grant a create joins.
    async fn prepare(&self, card: &ApprovalRequest, answer: &ToolApprovalAnswer, joinable: bool, join_grant_id: &RefCell<Option<String>>) -> Result<()> {
        join_grant_id.replace(None);
        if answer.grant.is_none() && !joinable {
            return Ok(());
        }
        // The caller must still be `full-access` (and not workflow-owned) when a grant is made or joined.
        let now = (self.caller_traits)(card.thread_id.clone()).await;
        let full = now.filter(|now| {
            !now.workflow_owned && now.runtime_mode == Some(RuntimeMode::FullAccess) && !(self.workflow_owned)(&card.thread_id)
        });
        let Some(grant) = answer.grant else {
            // The create joins the chat's grant only if the caller is still allowed one, and the grant still exists.
            let joined = if full.is_some() && !self.tools.is_read_only() {
                self.tools.chat_workflow_grant(&card.thread_id, &card.caller_project_path)
            } else {
                None
            };
            join_grant_id.replace(joined.map(|grant| grant.id));
            return Ok(());
        };
        if !full.is_some_and(|now| self.allowed_grant_options(card, &now).contains(&grant)) {
            let message = "This chat is no longer in Full access: approve without a grant.";
            return Err(ToolApprovalAnswerRefusal::new(ToolApprovalErrorCode::InvalidArgument, message).into());
        }
        if self.tools.is_read_only() {
            return Err(ToolApprovalAnswerRefusal::with_status(ToolApprovalErrorCode::AgentToolsUnavailable, READ_ONLY_GRANT, 503).into());
        }
        Ok(())
    }

    /// Record the grant an approved card chose: called by the executor once the call passed the post-card gate re-run. Only while the caller is
    /// still `full-access` and not workflow-owned; `None` (nothing recorded) otherwise, or when the store refuses.
    async fn commit_grant(&self, thread_id: &str, plan: PlannedGrant) -> Option<CommittedGrant> {
        if (self.workflow_owned)(thread_id) {
            return None;
        }
        let traits = (self.caller_traits)(thread_id.to_owned()).await?;
        if traits.workflow_owned || traits.runtime_mode != Some(RuntimeMode::FullAccess) || self.tools.is_read_only() {
            return None;
        }
        match self.tools.add_grant(&plan.input, Some(&plan.id)) {
            Ok(grant_id) => Some(CommittedGrant { grant_id, grant_scope: plan.input.scope }),
            Err(error) => {
                console::error(&format!("[agent-tools] could not record a grant {}", error.name()));
                None
            }
        }
    }

    /// The card's grant options narrowed to what the caller's current traits allow (§7.6, MUST 8).
    fn allowed_grant_options(&self, card: &ApprovalRequest, traits: &CallerTraits) -> Vec<GrantScope> {
        let Some(caller_runtime_mode) = traits.runtime_mode else { return vec![] };
        // Workspace-level data lies outside the caller's project wherever it is: never a grant, whatever the card offers.
        if card.workspace_targets.as_ref().is_some_and(|targets| !targets.is_empty()) {
            return vec![];
        }
        // A temp project not created yet, or another project in the scope, is never granted (Admin).
        let cross_project = card.family != ApprovalFamily::CrossProject
            && (card.scope.projects.iter().flatten().any(|project| project.path != card.caller_project_path)
                || card.pending_projects.as_ref().is_some_and(|pending| !pending.is_empty()));
        let allowed = grant_options_for(&GrantOptionsInput {
            family: card.family,
            caller_runtime_mode,
            workflow_owned: traits.workflow_owned,
            cross_project: cross_project || card.caller_project_path.is_empty(),
            workflow_referenced_prompt: card.workflow_referenced_prompt == Some(true),
        });
        card.grant_options.iter().copied().filter(|scope| allowed.contains(scope)).collect()
    }

    /// Whether a `create_workflow` card would join the chat's `workflows` grant: only a create, only where the card may offer a chat grant at all
    /// (the caller's own project, full-access).
    fn joinable_workflow_grant(&self, card: &ApprovalRequest, grant_options: &[GrantScope]) -> bool {
        if card.family != ApprovalFamily::Workflows
            || card.tool != "create_workflow"
            || card.workflow_id.is_some()
            || !grant_options.contains(&GrantScope::Chat)
        {
            return false;
        }
        self.tools.chat_workflow_grant(&card.thread_id, &card.caller_project_path).is_some()
    }

    /// What the answer names, and the grant it chose.
    fn commit(&self, card: &ApprovalRequest, answer: &ToolApprovalAnswer, join_grant_id: Option<String>) -> (ToolApprovalCommit, Option<PlannedGrant>) {
        let Some(scope) = answer.grant else {
            // Ruling: approving ONCE never widens a standing grant. Only a create the card said would join (decided at answer time) returns the
            // grant; the executor adds the new id after the create ran (`record_workflow_in_grant`). A plain approval of a run/update/delete joins
            // nothing.
            let grant_scope = join_grant_id.is_some().then_some(GrantScope::Chat);
            return (ToolApprovalCommit { grant_id: join_grant_id, grant_scope }, None);
        };
        // Planned, not recorded: the outcome's `commit_grant` records it once the call passed its re-gate.
        let input = NewAgentToolGrant {
            family: card.family.as_str().to_owned(),
            scope,
            project_path: card.caller_project_path.clone(),
            thread_id: card.thread_id.clone(),
            target_project_path: card.target_project_path.clone().filter(|_| card.family == ApprovalFamily::CrossProject),
            workflow_id: card.workflow_id.clone().filter(|_| card.family == ApprovalFamily::Workflows),
        };
        let id = self.tools.planned_grant_id(&input);
        (ToolApprovalCommit { grant_id: Some(id.clone()), grant_scope: Some(scope) }, Some(PlannedGrant { input, id }))
    }
}

#[async_trait(?Send)]
impl ApprovalPort for AgentToolsApprovalPort {
    /// `None` for a workflow-owned caller, else the store's `find_grant`.
    async fn find_grant(&self, query: &GrantQuery) -> Result<Option<Grant>> {
        if query.workflow_owned || (self.deps.workflow_owned)(&query.thread_id) {
            return Ok(None);
        }
        Ok(self.deps.tools.find_grant(query))
    }

    /// Opens the card and waits for its end; a `ToolError` when it may not open.
    async fn request(&self, card: ApprovalRequest, signal: AbortSignal) -> Result<ApprovalOutcome> {
        let Some(traits) = (self.deps.caller_traits)(card.thread_id.clone()).await else {
            return Err(ToolError::new("THREAD_NOT_FOUND", "This chat is no longer open.").into());
        };
        // boxes: a `spend` card (renting a box) opens for a workflow-owned chat too: its owner gets the card's push and may answer it in the
        // workflow's chat tab; unanswered, it expires (spec §13.1).
        if card.kind != ApprovalKind::Spend && (traits.workflow_owned || (self.deps.workflow_owned)(&card.thread_id)) {
            return Err(if card.kind == ApprovalKind::Admin {
                ToolError::new("ADMIN_NOT_AVAILABLE", "This chat runs inside an automated workflow: changes that need the user's approval are not available.")
            } else {
                ToolError::new("PERMISSION_DENIED", "This chat runs inside an automated workflow: nothing here can ask the user for approval.")
            }
            .into());
        }
        // The legacy kind: every tool is on already, so such a card would approve nothing.
        if card.kind == ApprovalKind::Toolset {
            return Err(ToolError::new("INVALID_ARGUMENT", "Toolset cards are no longer used: every Orquester tool is on in every chat.").into());
        }
        self.deps.open(card, signal, traits).await
    }

    /// Adds the created workflow's id to the chat's `workflows` grant named by `grant_id`: the one the approval created (`grant: "chat"`) or the
    /// one the card said the create would join. Without `grant_id` nothing joins (ruling: approving once never widens a grant).
    async fn record_workflow_in_grant(&self, input: WorkflowInGrant) -> Result<()> {
        if input.grant_id.is_empty() || (self.deps.workflow_owned)(&input.thread_id) {
            return Ok(());
        }
        let Some(traits) = (self.deps.caller_traits)(input.thread_id.clone()).await else { return Ok(()) };
        if traits.workflow_owned || traits.runtime_mode != Some(RuntimeMode::FullAccess) {
            return Ok(());
        }
        self.deps.tools.record_workflow_in_grant(&input)?;
        Ok(())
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
    let mut seen = HashSet::new();
    let mut id = Some(thread_id.to_owned());
    while let Some(current) = id.filter(|id| !seen.contains(id)) {
        let Some(summary) = tab(&current) else { return false };
        seen.insert(current);
        if matches!(summary.owner, Some(SessionOwner::Workflow(_))) {
            return true;
        }
        // The inheritable marker (stamped at creation) survives a closed creator's tab.
        if summary.lineage.as_ref().is_some_and(|lineage| lineage.workflow_owned) {
            return true;
        }
        id = summary.lineage.map(|lineage| lineage.parent_thread_id);
    }
    false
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
    Rc::new(move |thread_id| {
        let deps = deps.clone();
        Box::pin(async move {
            (deps.tab)(&thread_id)?;
            let mut runtime_mode = None;
            if let Some(api) = (deps.api)() {
                // The thread's head (`ThreadHead`): its permission mode is all this reads. A failure leaves it unknown.
                let read = api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(&thread_id), DaemonRequestOptions::default()).await;
                if let Ok(response) = read
                    && response.status == 200
                {
                    runtime_mode = response.body.pointer("/head/runtimeMode").and_then(Value::as_str).and_then(RuntimeMode::from_name);
                }
            }
            Some(CallerTraits { runtime_mode, workflow_owned: workflow_owned_from_tabs(&thread_id, |id| (deps.tab)(id)) })
        })
    })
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
}

impl AgentToolsRuntime {
    /// Whether `id` is an open chat tab.
    pub fn is_chat_session(&self, id: &str) -> bool {
        (self.deps.tab)(id).is_some()
    }

    /// A chat's agent, project (its CANONICAL root, as grants record it) and workflow-owned trait, or `None` when it is not an open chat.
    pub fn thread_info(&self, id: &str) -> Option<AgentToolsThreadInfo> {
        let tab = (self.deps.tab)(id)?;
        let agent = AgentAdapterId::from_name(&(self.deps.agent_of)(id)?)?;
        // Grants record the caller's CANONICAL project root (the executor's `caller_project_path`).
        Some(AgentToolsThreadInfo {
            agent,
            project_path: canonical_project_path(&tab.project_path),
            workflow_owned: workflow_owned_from_tabs(id, |id| Some((self.deps.tab)(id)?.tab)),
        })
    }

    /// Boot: read `agent-tools.json`, resolve cards left open by a previous run as `cancelled`.
    pub async fn load(&self) {
        self.tools.load().await;
        self.approvals.recover().await;
    }

    /// A chat tab closed: its pending cards are cancelled, its chat grants deleted.
    pub fn thread_closed(&self, thread_id: &str) {
        self.approvals.cancel_thread(thread_id);
        self.tools.remove_thread(thread_id);
    }

    /// Shutdown: pending cards cancelled, queued writes flushed.
    pub async fn shutdown(&self) {
        self.approvals.shutdown().await;
        self.tools.flush().await;
    }
}

/// The runtime over the appdir's `agent-tools.json` and card journal.
pub fn create_agent_tools_runtime(deps: AgentToolsRuntimeDeps) -> Rc<AgentToolsRuntime> {
    let logger = deps.logger.clone().unwrap_or_else(console::console);
    let publish = deps.publish.clone();
    let tools = AgentToolsService::new(AgentToolsServiceOptions {
        file: agent_tools_file(&deps.base_dir),
        publish: Some(Rc::new(move |payload| publish(AGENT_TOOLS_CHANNEL, AGENT_TOOLS_CHANGED_EVENT, json::to_value(&payload)))),
        project_exists: deps.project_exists.clone(),
        logger: Some(logger.clone()),
        ..AgentToolsServiceOptions::default()
    });
    let (publish, line_logger) = (deps.publish.clone(), logger.clone());
    let approvals = ToolApprovalRegistry::new(ToolApprovalRegistryOptions {
        on_change: Some(deps.on_approvals_changed.clone()),
        log: Some(Rc::new(move |line| line_logger.log(line))),
        journal_file: Some(agent_tool_approvals_journal_file(&deps.base_dir)),
        clock: deps.clock.clone(),
        timeout_ms: deps.timeout_ms,
        logger: Some(logger),
        ..ToolApprovalRegistryOptions::new(move |payload| publish("sessions", TOOL_APPROVAL_EVENT_TYPE, json::to_value(&payload)))
    });
    let tab: Rc<dyn Fn(&str) -> Option<TabLike>> = {
        let tab = deps.tab.clone();
        Rc::new(move |id| Some(tab(id)?.tab))
    };
    let port = AgentToolsApprovalPort::new(ApprovalPortDeps {
        registry: approvals.clone(),
        tools: tools.clone(),
        caller_traits: caller_traits_from_daemon(CallerTraitsDeps { tab: tab.clone(), api: deps.api.clone() }),
        workflow_owned: Rc::new(move |id| workflow_owned_from_tabs(id, |id| tab(id))),
    });
    Rc::new(AgentToolsRuntime { tools, approvals, port, deps })
}

/// Point the catalog executor (both transports) at this runtime: cards and grants through its port. Returns the disconnect, called at shutdown
/// BEFORE the runtime stops: from then on no card opens and no grant is honoured (the executor refuses `PERMISSION_DENIED`) while the transports
/// still serve. The port is cleared only while it is still this runtime's.
pub fn connect_executor(runtime: &AgentToolsRuntime, ports: &Rc<ExecutorPorts>) -> Box<dyn Fn()> {
    let port: Rc<dyn ApprovalPort> = runtime.port.clone();
    ports.set_approvals(Some(port.clone()));
    let ports = ports.clone();
    Box::new(move || {
        if ports.approvals().is_some_and(|current| Rc::ptr_eq(&current, &port)) {
            ports.set_approvals(None);
        }
    })
}

/// A project root as grants record it: realpath, else the resolved path; "" stays "".
pub fn canonical_project_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    fs::sync::realpath_native(path).unwrap_or_else(|_| resolve(&[path]))
}

#[cfg(test)]
#[path = "approval_port_test.rs"]
mod approval_port_test;
