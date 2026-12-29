//! Port of apps/daemon/src/mcp/catalog/contract.ts
//!
//! The Orquester tool contract: every tool is defined once, declares its audiences, chat
//! tier, toolset (a grouping tag) and scope claim, and is run only by the executor (`mcp/executor.rs`), for the external `/mcp`
//! server and the in-chat `orquester` server alike.
//!
//! Defining a tool: `define_tool(OrquesterTool::new(ToolSpec { … }, scope, run).with_approval(…))`. The functions of a tool take
//! its own argument struct; [`define_tool`] erases it, so the catalog, the executor and the tests hold [`AnyOrquesterTool`]s whose
//! arguments are the JSON object the schema parsed.
use async_trait::async_trait;
use indexmap::IndexMap;
use mcp_sdk::types::{CallToolResult, ToolAnnotations as SdkToolAnnotations};
use orq_api_5::api_pkg::{
    ApprovalPreviewSection, BoxPathMap, ToolApprovalGrantScope, ToolApprovalOutcome, ToolApprovalRememberOption, ToolApprovalScope,
    ToolApprovalSecretField, ToolTier,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CausedBy, InteractionMode, RuntimeMode, ThreadMessageOrigin, ThreadReplyMode, agent_adapter_label};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_config_3::config_pkg::agent_tools::{AgentToolGrantQuery, AgentToolGrantRecord};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::errors::ToolError;
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Promise, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::future::Future;
use std::rc::Rc;
use zod::ZodRawShape;

pub use orq_api_5::api_pkg::{AdminFamily, ApprovalFamily, ApprovalKind, SpendFamily, ToolsetId};

// --- Vocabulary ---

rt::string_enum! {
    /// Who a tool is advertised to: external MCP clients, in-chat agents, or both.
    pub enum Audience { External = "external", Chat = "chat" }
}

/// A tool's chat tier. External callers are full trust.
pub type Tier = ToolTier;

// --- The caller ---

/// Who calls. Derived by the DAEMON (the external transport's authentication, or the chat route's authenticated host request plus
/// the thread's own tab and head), never from arguments.
#[derive(Clone)]
pub enum ToolCaller {
    External,
    Thread(ThreadCaller),
}

impl ToolCaller {
    /// The calling chat; `None` for an external caller.
    pub fn thread(&self) -> Option<&ThreadCaller> {
        match self {
            Self::External => None,
            Self::Thread(caller) => Some(caller),
        }
    }

    /// `caller.kind === "external"`.
    pub fn is_external(&self) -> bool {
        matches!(self, Self::External)
    }
}

impl From<ThreadCaller> for ToolCaller {
    fn from(caller: ThreadCaller) -> Self {
        Self::Thread(caller)
    }
}

/// [`ThreadCaller::exchange`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerExchange {
    /// The exchange id.
    pub id: String,
    pub hop: i64,
}

/// A chat's call.
#[derive(Clone)]
pub struct ThreadCaller {
    pub thread_id: String,
    /// Its tab title (provenance names it).
    pub title: String,
    /// Canonical project root; "" when the chat is bound to no project (every target is then "other").
    pub project_path: String,
    /// The project's workspace name; "" with no project.
    pub workspace: String,
    pub cwd: String,
    /// How the chat spells paths when its CLI runs in a box that maps host paths (a Windows project box: `C:\orq\…`); absent for
    /// a chat on the host or in a POSIX box. Path arguments go through `caller_host_path` (`mcp/addressing.rs`).
    pub box_paths: Option<BoxPathMap>,
    /// The project box its CLI runs in (POSIX and Windows alike); absent for a chat on the host.
    pub project_box_id: Option<String>,
    pub agent_id: AgentAdapterId,
    /// Unique per call (the provider's tool-call id where it names one).
    pub call_id: String,
    /// The chat's permission mode NOW.
    pub runtime_mode: RuntimeMode,
    /// Its running turn is in plan mode.
    pub planning: bool,
    /// Its session record, or any lineage ancestor's, is owned by a workflow.
    pub workflow_owned: bool,
    /// The running turn's `caused_by`, or `None` for a user-authored turn.
    pub exchange: Option<CallerExchange>,
    /// Resolves true once the call's result reached the host; false when dropped.
    pub delivered: Option<Promise<bool>>,
}

/// The caller as a card names it: its agent's display name, "An agent" for an external caller.
pub fn agent_label(caller: &ToolCaller) -> &str {
    caller.thread().map_or("An agent", |caller| agent_adapter_label(caller.agent_id.as_str()))
}

/// The calling chat of a chat tool: the executor never serves one to an external caller (defence in depth).
pub fn chat_caller<'c>(caller: &'c ToolCaller, tool: &str) -> Result<&'c ThreadCaller> {
    caller.thread().ok_or_else(|| ToolError::new("TOOL_NOT_FOUND", format!("{tool} is a chat tool.")).into())
}

// --- Scope ---

/// A workflow temp project not created yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingProject {
    pub workspace: String,
}

/// A workspace-level target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTarget {
    pub workspace: String,
}

rt::string_enum! {
    /// The read class.
    #[derive(Default)]
    pub enum ScopeReads {
        #[default]
        None = "none",
        /// Lists, status, settings, ….
        Metadata = "metadata",
        /// Transcripts, files, diffs, ….
        Content = "content",
    }
}

rt::string_enum! {
    /// What a call does when it targets the caller itself.
    pub enum ScopeSelf { Allow = "allow", Refuse = "refuse", TitleOnly = "title-only" }
}

/// [`ScopeClaim::resolved`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeResolution {
    pub tier: Tier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_family: Option<AdminFamily>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_family: Option<SpendFamily>,
}

impl From<Tier> for ScopeResolution {
    /// `{ tier }` alone.
    fn from(tier: Tier) -> Self {
        Self { tier, admin_family: None, spend_family: None }
    }
}

/// What a call reads or changes, as the gate judges it. Computed by the tool's `scope` from the arguments. The default claims
/// nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeClaim {
    /// Canonical project paths read or changed (workflows: the whole union).
    pub projects: Vec<String>,
    /// Workflow temp projects not created yet, by workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_projects: Option<Vec<PendingProject>>,
    /// Projects the call reaches that cannot be classified: a server-validated stored path (a saved prompt's first checkout) whose
    /// directory is no project any more. Never `own`: a boundary card naming it in every permission mode, never grantable (an
    /// Admin call reaching one is cross-project); a workflow-owned caller is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_projects: Option<Vec<String>>,
    /// Workspace-level targets: data a workspace owns outside any of its projects (its own todo lists), by workspace name. The
    /// gate classifies each against the caller's workspace: its own, or another (below Full access a card, never a refusal;
    /// an Act in another workspace is always a card). Such a target is outside the caller's project, so an Admin call reaching one
    /// is never granted.
    ///
    /// ONLY for user-visible, undoable data, by analogy with the matrix's Global row (in its own workspace a chat may change it
    /// without a card). Anything that affects other projects' sessions or execution (the workspace's git identity, its settings,
    /// what its chats or workflows run) is not a workspace target: such a tool is Admin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces: Option<Vec<String>>,
    /// Sessions read or acted on.
    pub sessions: Vec<String>,
    pub reads: ScopeReads,
    /// Changes Orquester state (plan mode refuses a data-changing Act).
    pub writes: bool,
    /// Sessions the call causes a turn in: the turn policy and the exchange apply to each.
    pub causes_turn_in: Vec<String>,
    /// Refusal text when a target is not the caller's own child (lineage parent + `agent_created`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_children_only: Option<String>,
    /// TS's `self`: what the call does when it targets the caller itself.
    #[serde(default, rename = "self", skip_serializing_if = "Option::is_none")]
    pub self_: Option<ScopeSelf>,
    /// Filesystem paths the call reads or uses as cwd: each must lie inside a project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// What only `scope`'s own lookup can tell about THIS call (a stored record's state, e.g. whether a saved prompt is agent-made
    /// or used by a workflow): read by the tool's per-call `tier` / `admin_family`. Ignored for a tool whose tier is fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ScopeResolution>,
}

/// The time as the call's functions read it, epoch ms.
pub type NowFn = Rc<dyn Fn() -> i64>;

/// What `scope` and `approval` may use: the call context before any approval exists. A [`CallContext`] derefs to it.
#[derive(Clone)]
pub struct ScopeContext {
    /// The daemon's own REST API, in-process: every gate the GUI meets applies by construction.
    pub api: Rc<dyn DaemonApi>,
    /// Aborted when the caller goes away; every wait honours it.
    pub signal: AbortSignal,
    pub now: NowFn,
    pub caller: ToolCaller,
}

impl ScopeContext {
    /// `ctx.now()`.
    pub fn now(&self) -> i64 {
        (self.now)()
    }
}

/// What a tool working on the calling chat alone claims: that chat, itself allowed.
pub fn own_chat_claim(ctx: &ScopeContext, reads: ScopeReads, writes: bool) -> ScopeClaim {
    let sessions = ctx.caller.thread().map(|caller| caller.thread_id.clone()).into_iter().collect();
    ScopeClaim { sessions, self_: Some(ScopeSelf::Allow), reads, writes, ..Default::default() }
}

// --- Approvals: the port is implemented in `agent_tools/approval_port.rs` ---

pub type GrantQuery = AgentToolGrantQuery;
pub type Grant = AgentToolGrantRecord;

/// What a tool's `approval` returns: the card's content. The executor adds the kind, family, scope projects with their git
/// identities, grant options, deadline, and freezes the arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPreview {
    /// One line, composed from structured arguments ("Claude wants to add the skill `x` to Claude Code").
    pub title: String,
    /// For a tool whose `admin_family` depends on the arguments, the one this call is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<AdminFamily>,
    /// The scope badge text ("Global — every Claude Code chat").
    pub scope_label: String,
    /// The WHOLE preview. Over `TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES` → `PREVIEW_TOO_LARGE`.
    pub sections: Vec<ApprovalPreviewSection>,
    /// Masked inputs the card asks for (`{ask: true}` values, workflow secrets).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_fields: Option<Vec<ToolApprovalSecretField>>,
    /// Everything the preview read, frozen: `name -> revision | sha256 | commit`. `run` re-verifies each immediately before
    /// writing and refuses `PREVIEW_STALE` on any mismatch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pins: Option<IndexMap<String, String>>,
    /// `workflows` family: the workflow acted on (grant coverage). Absent for a create.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// `workflows` family raised by a saved-prompt edit a workflow references: never grantable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_referenced_prompt: Option<bool>,
    /// `workflows` family: the OTHER workflows the call runs or wires in (sub-workflows, recursively). A grant covers the call only
    /// when the same grant also covers each of them (a grant covers only workflows created or approved in that chat). A grant
    /// the user CHOOSES on such a card (`grant_chosen`) is made for the workflow AND these, so the card must name each of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_workflow_ids: Option<Vec<String>>,
    /// `workflows` family, update and delete cards: every OTHER workflow that runs `workflow_id` as a sub-workflow, directly or
    /// through others (a run changes nothing they run, so run cards carry none). A change to `workflow_id` changes what they run,
    /// so a grant covers the call only when the same grant covers each of them too, and the card offers a grant only then. Never
    /// added to a grant (unlike `child_workflow_ids`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_workflow_ids: Option<Vec<String>>,
    /// This call is never covered by a grant and its card offers none (e.g. a scope member that no longer resolves: fail closed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ungrantable: Option<bool>,
    /// A second way to approve that also remembers this call in the tool's own records (secrets: "Always allow" adds the command
    /// to each secret's allowed commands). The answer reaches `run` as [`CallApproval::remember`]; it is never a grant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remember_option: Option<ToolApprovalRememberOption>,
}

/// One card the executor asks the port to show and wait on.
///
/// The port re-checks what it can from these (defence in depth; the gate stays authoritative): grant options are narrowed to what
/// the caller's CURRENT traits allow, with `pending_projects` / `workflow_referenced_prompt` / other projects in `scope` never
/// grantable.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub thread_id: String,
    /// The caller's canonical project root ("" when it has none): the project a grant is recorded for.
    pub caller_project_path: String,
    pub tool: String,
    pub kind: ApprovalKind,
    pub family: ApprovalFamily,
    pub title: String,
    pub scope: ToolApprovalScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The whole preview; the port derives the ≤ 64 KiB summary (`summarize_approval_preview`).
    pub sections: Vec<ApprovalPreviewSection>,
    pub secret_fields: Vec<ToolApprovalSecretField>,
    /// `grant_options_for(…)` at card time.
    pub grant_options: Vec<ToolApprovalGrantScope>,
    /// `workflows` grants: the workflow the approval covers (a create's new id is added after it runs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// `cross-project` grants: the target project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_project_path: Option<String>,
    /// [`ApprovalPreview::workflow_referenced_prompt`]: never grantable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_referenced_prompt: Option<bool>,
    /// [`ScopeClaim::pending_projects`]: never grantable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_projects: Option<Vec<PendingProject>>,
    /// [`ScopeClaim::workspaces`]: workspace-level data the call reaches (own workspace included), never grantable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_targets: Option<Vec<WorkspaceTarget>>,
    /// [`ApprovalPreview::remember_option`]: shown as its own button; answered `remember: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remember_option: Option<ToolApprovalRememberOption>,
    /// Resolves once the call's result reached the host (the tool row's outcome `not_delivered` otherwise).
    #[serde(skip)]
    pub delivered: Option<Promise<bool>>,
}

rt::string_enum! {
    /// Why a card ended `cancelled`. Absent: unknown (an older port). The card's own deadline is never a cancellation: it ends
    /// `timed_out`.
    pub enum ApprovalCancelReason {
        /// The waiting call went away (its signal).
        Aborted = "aborted",
        /// The chat tab closed.
        Closed = "closed",
        /// Orquester is shutting down.
        Restarting = "restarting",
    }
}

/// What [`CommitGrant`] recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedGrant {
    pub grant_id: String,
    pub grant_scope: ToolApprovalGrantScope,
}

/// [`ApprovedOutcome::commit_grant`]. Equal only to itself.
#[derive(Clone)]
pub struct CommitGrant(Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<CommittedGrant>>>>);

impl CommitGrant {
    /// `async () => …`.
    pub fn new<F: Future<Output = Result<Option<CommittedGrant>>> + 'static>(commit: impl Fn() -> F + 'static) -> Self {
        Self(Rc::new(move || Box::pin(commit())))
    }

    /// Records the grant; `None` when none could be.
    pub fn call(&self) -> LocalBoxFuture<'static, Result<Option<CommittedGrant>>> {
        (self.0)()
    }
}

impl std::fmt::Debug for CommitGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CommitGrant")
    }
}

impl PartialEq for CommitGrant {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// The `approved` case of an [`ApprovalOutcome`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApprovedOutcome {
    pub approval_id: String,
    pub grant_id: Option<String>,
    /// With `grant_id`: that grant's reach (the scope the user chose, or the chat grant a create joined).
    pub grant_scope: Option<ToolApprovalGrantScope>,
    /// The grant scope the user CHOSE on this card; absent for approve-once (a create joining the chat's grant included).
    pub grant_chosen: Option<ToolApprovalGrantScope>,
    /// With `grant_chosen`, from the real port: the grant is NOT recorded yet. The executor calls this once the post-card gate
    /// re-run passed, so a call refused there leaves no grant behind. Resolves the recorded grant (its id may differ from
    /// `grant_id` when an equal grant appeared meanwhile), or `None` when none could be (the caller left Full access, the store is
    /// read-only): the call then proceeds as approved once. Absent: the grant (if any) is already recorded.
    pub commit_grant: Option<CommitGrant>,
    /// For this one write only.
    pub secrets: Option<IndexMap<String, String>>,
    /// The user chose the card's `remember_option`.
    pub remember: bool,
}

/// How a card ended, for the waiting call.
#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalOutcome {
    Approved(ApprovedOutcome),
    Denied { approval_id: String, reason: Option<String> },
    TimedOut { approval_id: String },
    Cancelled { approval_id: String, reason: Option<ApprovalCancelReason> },
}

impl ApprovalOutcome {
    /// Approved once, with nothing else.
    pub fn approved(approval_id: impl Into<String>) -> Self {
        Self::Approved(ApprovedOutcome { approval_id: approval_id.into(), ..ApprovedOutcome::default() })
    }

    /// TS's `outcome.outcome`.
    pub fn outcome(&self) -> ToolApprovalOutcome {
        match self {
            Self::Approved(_) => ToolApprovalOutcome::Approved,
            Self::Denied { .. } => ToolApprovalOutcome::Denied,
            Self::TimedOut { .. } => ToolApprovalOutcome::TimedOut,
            Self::Cancelled { .. } => ToolApprovalOutcome::Cancelled,
        }
    }

    pub fn approval_id(&self) -> &str {
        match self {
            Self::Approved(ApprovedOutcome { approval_id, .. })
            | Self::Denied { approval_id, .. }
            | Self::TimedOut { approval_id }
            | Self::Cancelled { approval_id, .. } => approval_id,
        }
    }

    /// `{ ...outcome, approvalId }`.
    pub fn with_approval_id(mut self, id: impl Into<String>) -> Self {
        match &mut self {
            Self::Approved(ApprovedOutcome { approval_id, .. })
            | Self::Denied { approval_id, .. }
            | Self::TimedOut { approval_id }
            | Self::Cancelled { approval_id, .. } => *approval_id = id.into(),
        }
        self
    }
}

impl From<ApprovedOutcome> for ApprovalOutcome {
    fn from(outcome: ApprovedOutcome) -> Self {
        Self::Approved(outcome)
    }
}

/// What [`ApprovalPort::record_workflow_in_grant`] is given.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowInGrant {
    pub thread_id: String,
    pub caller_project_path: String,
    pub workflow_id: String,
    pub grant_id: String,
}

/// The executor's view of approvals and grants.
#[async_trait(?Send)]
pub trait ApprovalPort {
    /// The grant covering a gated call, or `None` (config's `find_grant` rules; `last_used_at` stamped on a hit).
    async fn find_grant(&self, query: &GrantQuery) -> Result<Option<Grant>>;
    /// Open a card and wait for the user, the deadline or `signal` (→ `Cancelled`).
    async fn request(&self, card: ApprovalRequest, signal: AbortSignal) -> Result<ApprovalOutcome>;
    /// After an approved `create_workflow` ran, or, for the sub-workflows a card named, once the grant the user chose on it was
    /// recorded (after the post-card re-gate): add the workflow's id to the chat's `workflows` grant named by `grant_id`, the
    /// approved outcome's (the grant the approval created with `grant: "chat"`, or the one the card said the create would join).
    /// Called ONLY with that id: approving once never widens a standing grant. A no-op when `grant_id` is not that chat's
    /// `workflows` chat grant in `caller_project_path`, or when the caller is no longer `full-access`.
    async fn record_workflow_in_grant(&self, input: WorkflowInGrant) -> Result<()>;
}

// --- The call context ---

/// The last argument of [`CallTurn::provenance`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProvenanceOptions {
    /// `Some(false)` (with [`ThreadReplyMode::None`]): the receiver may not message the caller back, and is told so.
    pub sender_reachable: Option<bool>,
}

/// [`CallTurn::provenance`]'s function.
pub type ProvenanceFn = Rc<dyn Fn(ThreadMessageOrigin, &str, ThreadReplyMode, ProvenanceOptions) -> String>;

/// What a turn this call causes is started with.
#[derive(Clone)]
pub struct CallTurn {
    /// The interaction mode of a turn this call causes (plan carries on).
    pub interaction_mode: InteractionMode,
    pub provenance: ProvenanceFn,
    /// The `caused_by` of a turn this call causes; absent for external callers' turns.
    pub caused_by: Option<CausedBy>,
}

impl CallTurn {
    /// An external caller's: the default mode, no provenance header, no `caused_by`.
    pub fn external() -> Self {
        Self { interaction_mode: InteractionMode::Default, provenance: Rc::new(|_origin, text, _reply_mode, _opts| text.to_owned()), caused_by: None }
    }

    /// The text with its provenance header (v2) for a turn this call causes.
    pub fn provenance(&self, origin: ThreadMessageOrigin, text: &str, reply_mode: ThreadReplyMode, opts: ProvenanceOptions) -> String {
        (self.provenance)(origin, text, reply_mode, opts)
    }
}

rt::string_enum! {
    /// [`CallApproval::outcome`].
    pub enum CallApprovalOutcome { Approved = "approved", Granted = "granted" }
}

/// [`CallContext::approval`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallApproval {
    pub outcome: CallApprovalOutcome,
    pub approval_id: Option<String>,
    pub grant_id: Option<String>,
    /// Card secret values for this write only: never logged, stored, returned.
    pub secrets: Option<IndexMap<String, String>>,
    /// The user approved with the card's `remember_option` (the tool keeps what it remembers).
    pub remember: bool,
    /// The frozen pins ([`ApprovalPreview::pins`]) to re-verify before writing.
    pub pins: Option<IndexMap<String, String>>,
}

impl CallApproval {
    /// `{ outcome }` alone.
    pub const fn new(outcome: CallApprovalOutcome) -> Self {
        Self { outcome, approval_id: None, grant_id: None, secrets: None, remember: false, pins: None }
    }
}

/// What `run` works with. `api`, `signal`, `now()` and `caller` are read through the [`ScopeContext`] it derefs to.
#[derive(Clone)]
pub struct CallContext {
    pub base: ScopeContext,
    /// The claim `scope` returned for this call, what the gate judged (set by the executor; absent where a test builds the context
    /// by hand). A tool whose target can move between `scope` and `run` compares against it.
    pub scope: Option<ScopeClaim>,
    pub turn: CallTurn,
    /// `request_secret`'s port; absent where none is wired (tests).
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    /// Set when an OLD agent host called a legacy chat name that the daemon aliases onto this tool
    /// (`session_tools/legacy_aliases.rs`) and the alias keeps the old semantics a mapped argument cannot say:
    /// `thread_send` with `wait` is `send_message` `reply: "wait"` WITHOUT the queue rule's notify conversion (a timeout returns,
    /// nothing is delivered later). The tool's own name is unchanged; only the semantics the legacy caller was promised differ.
    pub legacy_alias: Option<String>,
    /// Set when the call passed a card or a grant.
    pub approval: Option<CallApproval>,
}

impl CallContext {
    /// A context with only what is required.
    pub fn new(base: ScopeContext, turn: CallTurn) -> Self {
        Self { base, scope: None, turn, secret_requests: None, legacy_alias: None, approval: None }
    }
}

rt::extends!(CallContext.base: ScopeContext);

// --- The tool ---

/// MCP tool annotations: hints describing the MOST dangerous action the tool can take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

impl From<ToolAnnotations> for SdkToolAnnotations {
    fn from(annotations: ToolAnnotations) -> Self {
        let ToolAnnotations { read_only_hint, destructive_hint, idempotent_hint, open_world_hint } = annotations;
        Self { read_only_hint, destructive_hint, idempotent_hint, open_world_hint, ..Self::default() }
    }
}

/// A call's arguments as the audience's schema parsed them: unknown keys refused, defaults applied.
pub type ToolArgs = Map<String, Value>;

/// What a tool's `run` answers. The executor sends an object through `ok()`, unless it has a `content` array: that one TS takes
/// for a `CallToolResult` whichever way it was built.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolRunResult {
    /// A JSON object.
    Object(Map<String, Value>),
    /// A result the tool built itself (an image, a text).
    Result(CallToolResult),
}

impl ToolRunResult {
    /// `value`, which must serialise to an object, as the JSON answer.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self> {
        match rt::json::to_value(value) {
            Value::Object(object) => Ok(Self::Object(object)),
            _ => Err(rt::Error::type_error("A tool result must be an object")),
        }
    }

    /// The JSON answer; `None` for a result the tool built itself.
    pub fn as_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Object(object) => Some(object),
            Self::Result(_) => None,
        }
    }

    /// The result the tool built itself; `None` for a JSON answer.
    pub fn as_result(&self) -> Option<&CallToolResult> {
        match self {
            Self::Object(_) => None,
            Self::Result(result) => Some(result),
        }
    }
}

impl From<Map<String, Value>> for ToolRunResult {
    fn from(object: Map<String, Value>) -> Self {
        Self::Object(object)
    }
}

impl From<CallToolResult> for ToolRunResult {
    fn from(result: CallToolResult) -> Self {
        Self::Result(result)
    }
}

/// A property of a tool that is fixed, or decided per call from the arguments and the resolved scope claim. Called by the executor
/// AFTER `scope`, once per call.
pub enum PerCall<A, T> {
    Fixed(T),
    ByCall(Rc<dyn Fn(&A, &ScopeClaim) -> Result<T>>),
}

impl<A, T: Clone> PerCall<A, T> {
    /// `(args, scope) => value`.
    pub fn by(decide: impl Fn(&A, &ScopeClaim) -> T + 'static) -> Self {
        Self::ByCall(Rc::new(move |args, scope| Ok(decide(args, scope))))
    }

    /// The value for one call. Fails only when an erased tool's arguments do not read as its argument struct.
    pub fn resolve(&self, args: &A, scope: &ScopeClaim) -> Result<T> {
        match self {
            Self::Fixed(value) => Ok(value.clone()),
            Self::ByCall(decide) => decide(args, scope),
        }
    }

    /// The value when no call decides it.
    pub fn fixed(&self) -> Option<&T> {
        match self {
            Self::Fixed(value) => Some(value),
            Self::ByCall(_) => None,
        }
    }
}

impl<A, T: Clone> Clone for PerCall<A, T> {
    fn clone(&self) -> Self {
        match self {
            Self::Fixed(value) => Self::Fixed(value.clone()),
            Self::ByCall(decide) => Self::ByCall(decide.clone()),
        }
    }
}

impl<A, T> From<T> for PerCall<A, T> {
    fn from(value: T) -> Self {
        Self::Fixed(value)
    }
}

/// [`OrquesterTool::scope`].
pub type ScopeFn<A> = Rc<dyn Fn(A, ScopeContext) -> LocalBoxFuture<'static, Result<ScopeClaim>>>;
/// [`OrquesterTool::approval`].
pub type ApprovalFn<A> = Rc<dyn Fn(A, ScopeContext) -> LocalBoxFuture<'static, Result<ApprovalPreview>>>;
/// [`OrquesterTool::run`].
pub type RunFn<A> = Rc<dyn Fn(A, CallContext) -> LocalBoxFuture<'static, Result<ToolRunResult>>>;

/// The data every tool must state: what [`OrquesterTool::new`] takes. Each field is [`OrquesterTool`]'s.
pub struct ToolSpec<A = ToolArgs> {
    pub name: String,
    pub title: String,
    pub description: String,
    pub input: ZodRawShape,
    pub audiences: Vec<Audience>,
    pub toolset: ToolsetId,
    /// `Tier::Read.into()`, or [`PerCall::by`].
    pub tier: PerCall<A, Tier>,
    pub annotations: ToolAnnotations,
}

/// A tool whose functions take the arguments as `A`.
pub struct OrquesterTool<A = ToolArgs> {
    /// `^[a-z][a-z0-9_]{0,47}$`; external names win.
    pub name: String,
    pub title: String,
    /// ≤ 1 000 bytes (`html_render` / `html_preview` ≤ 2 000).
    pub description: String,
    /// Appended for chat callers only.
    pub chat_note: Option<String>,
    /// Appended for external callers only.
    pub external_note: Option<String>,
    pub input: ZodRawShape,
    /// Keys stripped from the external schema (an external call naming one is `INVALID_ARGUMENT`).
    pub chat_only_input: Vec<String>,
    /// Keys stripped from the chat schema.
    pub external_only_input: Vec<String>,
    pub audiences: Vec<Audience>,
    /// The group it is filed under (`TOOLSETS`; external `_meta["orquester/toolset"]`). Never a switch: every chat tool is on in
    /// every chat.
    pub toolset: ToolsetId,
    /// The chat tier, fixed or per call: from the arguments (e.g. `dryRun` → read) and the resolved scope claim
    /// ([`ScopeClaim::resolved`], what `scope` looked up). The gate, the card, grant options and the turn policy all use that one
    /// value. Advertised as its widest (`admin`) wherever no call is at hand (external `_meta`, TOOLSETS badges).
    pub tier: PerCall<A, Tier>,
    /// Required when the tier can be `admin`; per call like `tier`.
    pub admin_family: Option<PerCall<A, AdminFamily>>,
    /// Allowed while the caller plans even though it changes something (`html_render`, `request_secret`, …).
    pub plan_safe: bool,
    /// Every call spends the owner's money (`create_box`): a `spend` card of this family in EVERY
    /// permission mode, workflow-owned and agent-to-agent chats included (nobody may be watching: the card waits, a push goes out,
    /// and it expires as `APPROVAL_TIMEOUT`), never covered or offered a grant, refused while planning. Requires `approval`. Per
    /// call (`open_device` spends only when it must rent a host the owner did not pre-approve, which its `scope` looks up into
    /// [`ScopeResolution::spend_family`]): `None` = no spend card for this call.
    pub spend_family: PerCall<A, Option<SpendFamily>>,
    pub scope: ScopeFn<A>,
    /// The card's content; required when the tier can be `admin`, and with `spend_family`.
    pub approval: Option<ApprovalFn<A>>,
    pub annotations: ToolAnnotations,
    /// Result keys whose string values are secrets handed to the agent (masked by the host afterwards). Empty: none.
    pub secret_result_keys: Vec<String>,
    /// Chat: never deferred behind a harness's tool search (Claude Code's `_meta` `anthropic/alwaysLoad`): the full entry is in
    /// every request, not just its name. Only for a tool agents miss when they see the name alone, and that the tool-use eval shows
    /// they then use.
    pub always_load: bool,
    /// Called ONLY by the executor, with the frozen arguments.
    pub run: RunFn<A>,
}

impl<A: 'static> OrquesterTool<A> {
    /// A tool with only what is required: `scope` is `async (args, ctx) => ScopeClaim`, `run` is `async (args, ctx) => result`, a
    /// JSON object or a `CallToolResult`. The `with_…` methods add the rest.
    pub fn new<S, SF, R, RF, O>(spec: ToolSpec<A>, scope: S, run: R) -> Self
    where
        S: Fn(A, ScopeContext) -> SF + 'static,
        SF: Future<Output = Result<ScopeClaim>> + 'static,
        R: Fn(A, CallContext) -> RF + 'static,
        RF: Future<Output = Result<O>> + 'static,
        O: Into<ToolRunResult>,
    {
        let ToolSpec { name, title, description, input, audiences, toolset, tier, annotations } = spec;
        Self {
            name,
            title,
            description,
            chat_note: None,
            external_note: None,
            input,
            chat_only_input: vec![],
            external_only_input: vec![],
            audiences,
            toolset,
            tier,
            admin_family: None,
            plan_safe: false,
            spend_family: PerCall::Fixed(None),
            scope: Rc::new(move |args, ctx| Box::pin(scope(args, ctx))),
            approval: None,
            annotations,
            secret_result_keys: vec![],
            always_load: false,
            run: Rc::new(move |args, ctx| {
                let answer = run(args, ctx);
                Box::pin(async move { Ok(answer.await?.into()) })
            }),
        }
    }

    pub fn with_chat_note(mut self, note: impl Into<String>) -> Self {
        self.chat_note = Some(note.into());
        self
    }

    pub fn with_external_note(mut self, note: impl Into<String>) -> Self {
        self.external_note = Some(note.into());
        self
    }

    pub fn with_chat_only_input(mut self, keys: &[&str]) -> Self {
        self.chat_only_input = keys.iter().map(|&key| key.to_owned()).collect();
        self
    }

    pub fn with_external_only_input(mut self, keys: &[&str]) -> Self {
        self.external_only_input = keys.iter().map(|&key| key.to_owned()).collect();
        self
    }

    /// An [`AdminFamily`], or [`PerCall::by`].
    pub fn with_admin_family(mut self, family: impl Into<PerCall<A, AdminFamily>>) -> Self {
        self.admin_family = Some(family.into());
        self
    }

    pub fn with_plan_safe(mut self) -> Self {
        self.plan_safe = true;
        self
    }

    /// `Some(family)`, or [`PerCall::by`].
    pub fn with_spend_family(mut self, family: impl Into<PerCall<A, Option<SpendFamily>>>) -> Self {
        self.spend_family = family.into();
        self
    }

    pub fn with_secret_result_keys(mut self, keys: &[&str]) -> Self {
        self.secret_result_keys = keys.iter().map(|&key| key.to_owned()).collect();
        self
    }

    pub fn with_always_load(mut self) -> Self {
        self.always_load = true;
        self
    }

    /// `async (args, ctx) => ApprovalPreview`.
    pub fn with_approval<F: Future<Output = Result<ApprovalPreview>> + 'static>(mut self, approval: impl Fn(A, ScopeContext) -> F + 'static) -> Self {
        self.approval = Some(Rc::new(move |args, ctx| Box::pin(approval(args, ctx))));
        self
    }
}

impl<A> OrquesterTool<A> {
    /// `tool.scope(args, ctx)`.
    pub fn scope(&self, args: A, ctx: ScopeContext) -> LocalBoxFuture<'static, Result<ScopeClaim>> {
        (self.scope)(args, ctx)
    }

    /// `tool.approval?.(args, ctx)`.
    pub fn approval(&self, args: A, ctx: ScopeContext) -> Option<LocalBoxFuture<'static, Result<ApprovalPreview>>> {
        self.approval.as_ref().map(|approval| approval(args, ctx))
    }

    /// `tool.run(args, ctx)`.
    pub fn run(&self, args: A, ctx: CallContext) -> LocalBoxFuture<'static, Result<ToolRunResult>> {
        (self.run)(args, ctx)
    }
}

/// Any tool, whatever its argument struct (each one is checked by [`define_tool`]). A clone is the same tool: compare with
/// `Rc::ptr_eq`.
pub type AnyOrquesterTool = Rc<OrquesterTool>;

/// TS's identity helper that infers a tool's argument type: here it erases the type, so that every function of the tool reads its
/// `A` from the parsed arguments. Arguments that do not read as an `A` (never the case after the tool's own schema) fail the
/// function they were given to.
pub fn define_tool<A: DeserializeOwned + 'static>(tool: OrquesterTool<A>) -> AnyOrquesterTool {
    let OrquesterTool { scope, approval, run, .. } = tool;
    Rc::new(OrquesterTool {
        name: tool.name,
        title: tool.title,
        description: tool.description,
        chat_note: tool.chat_note,
        external_note: tool.external_note,
        input: tool.input,
        chat_only_input: tool.chat_only_input,
        external_only_input: tool.external_only_input,
        audiences: tool.audiences,
        toolset: tool.toolset,
        tier: erase_per_call(tool.tier),
        admin_family: tool.admin_family.map(erase_per_call),
        plan_safe: tool.plan_safe,
        spend_family: erase_per_call(tool.spend_family),
        scope: erase(scope),
        approval: approval.map(erase),
        annotations: tool.annotations,
        secret_result_keys: tool.secret_result_keys,
        always_load: tool.always_load,
        run: erase(run),
    })
}

/// A tool function of `A` as one of the parsed arguments.
type Erasable<A, C, T> = Rc<dyn Fn(A, C) -> LocalBoxFuture<'static, Result<T>>>;

fn erase<A: DeserializeOwned + 'static, C: 'static, T: 'static>(call: Erasable<A, C, T>) -> Erasable<ToolArgs, C, T> {
    Rc::new(move |args, ctx| match rt::json::from_value::<A>(Value::Object(args)) {
        Ok(args) => call(args, ctx),
        Err(error) => Box::pin(async move { Err(error) }),
    })
}

fn erase_per_call<A: DeserializeOwned + 'static, T: 'static>(value: PerCall<A, T>) -> PerCall<ToolArgs, T> {
    match value {
        PerCall::Fixed(value) => PerCall::Fixed(value),
        PerCall::ByCall(decide) => PerCall::ByCall(Rc::new(move |args, scope| decide(&rt::json::from_value(Value::Object(args.clone()))?, scope))),
    }
}

// --- What an audience is served ---

/// The keys an audience never sees: the other audience's only-inputs.
fn stripped_keys(tool: &AnyOrquesterTool, audience: Audience) -> &[String] {
    match audience {
        Audience::External => &tool.chat_only_input,
        Audience::Chat => &tool.external_only_input,
    }
}

/// The tool's input shape as `audience` is served it.
pub fn audience_shape(tool: &AnyOrquesterTool, audience: Audience) -> ZodRawShape {
    let stripped = stripped_keys(tool, audience);
    tool.input.iter().filter(|(key, _)| !stripped.contains(key)).map(|(key, schema)| (key.clone(), schema.clone())).collect()
}

/// The description one audience reads: the shared text plus that audience's note.
pub fn audience_description(tool: &AnyOrquesterTool, audience: Audience) -> String {
    let note = match audience {
        Audience::External => &tool.external_note,
        Audience::Chat => &tool.chat_note,
    };
    match rt::json::non_empty(note.as_deref()) {
        Some(note) => format!("{} {note}", tool.description),
        None => tool.description.clone(),
    }
}

// --- Annotation presets (as the external server has spelled them) ---

/// `open_world_hint: false` says a tool touches only the daemon's own state. A read qualifies; a tool that drives an agent does
/// not (the agent it drives can reach anything), so it keeps the default.
pub const READ_ONLY: ToolAnnotations =
    ToolAnnotations { read_only_hint: Some(true), destructive_hint: None, idempotent_hint: Some(true), open_world_hint: Some(false) };
pub const MUTATING: ToolAnnotations =
    ToolAnnotations { read_only_hint: Some(false), destructive_hint: Some(false), idempotent_hint: Some(false), open_world_hint: None };
pub const MUTATING_IDEMPOTENT: ToolAnnotations = ToolAnnotations { idempotent_hint: Some(true), ..MUTATING };
pub const DESTRUCTIVE: ToolAnnotations = ToolAnnotations { destructive_hint: Some(true), ..MUTATING_IDEMPOTENT };

/// A write that stays inside the daemon's own state: the same hints, and no open world.
pub const fn closed_world(annotations: ToolAnnotations) -> ToolAnnotations {
    ToolAnnotations { open_world_hint: Some(false), ..annotations }
}

#[cfg(test)]
#[path = "contract_test.rs"]
mod contract_test;
