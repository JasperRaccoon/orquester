//! Port of apps/daemon/src/mcp/views.ts
//!
//! A view's fields are in the order TS writes them: its JSON key order.
use super::profiles::{ProfileRef, profile_names, profile_ref};
use super::reads::{read_thread, require_chat_session};
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::activity_ladder::{ChatActivityRung, resolve_chat_activity};
use orq_api_5::api_pkg::{RegistryKind, SYSTEM_ACCOUNT_ID, SessionActivityState, SessionAttention, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, AgentChatGoalSummary, AgentGoal, AgentGoalStatus, ApprovalDecision, ApprovalOption, BackgroundLiveness,
    LatestTurnSummary, ProviderOptionSelection, ProviderOptionSelectionValue, ProviderRequestKind, RuntimeMode, RuntimeSubagent,
    RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus, ThreadActivityItem, ThreadHeadReply, ThreadItem, ThreadLineageRelation,
    ThreadSessionStatus, ThreadSnapshotPayload, UserInputResponseMode, agent_chat_routes, is_unfinished_goal, last_reply_of, parse_thread_goal,
    started_turns,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, cap_text, clip_text, result_bytes};
use orq_mcp_2::mcp::addressing::{ProjectRef, project_names_for};
use orq_mcp_3::mcp::agents::{AgentSupports, provider_rows, supports_from};
use orq_mcp_3::mcp::transcript::{
    FitRosterRow, SUBAGENT_TEXT_CHARS, WorkflowProgress, cut_tail, fit_roster, grouped_roster, proposed_plan, sized, workflow_fields,
};
use rt::json::{delete, get, get_bool, get_num, get_str, non_empty, stringify, to_value, truthy_opt};
use rt::{Result, num, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The main agent's answer in a turn (`thread_head.rs`, where the host's head reads it too), and the states a turn ends in:
/// re-exported for the daemon's readers that import them from here.
pub use orq_api_agent_chat_13::api_pkg::agent_chat::{SETTLED_TURN_STATES, assistant_text_for_turn};

const VIEW_TEXT_CAP: usize = 16_384;
/// The most a session detail takes, in UTF-8 bytes of its JSON: `ok()`'s cap less room for what a tool returns beside it (`seq`,
/// `applied`, …, well under 1 KB). send_message and implement_plan, which add `pending`, fit the detail again in what their own
/// fields leave (`fit_detail`, tools/messages).
const SESSION_DETAIL_BYTES: i64 = MAX_RESULT_BYTES - 1_000;
/// §4.3's default four with the GUI's labels (`banner-model.ts` `DEFAULT_APPROVAL_OPTIONS`), listed approve-first as spec §6.2 does.
const DEFAULT_APPROVAL_DECISIONS: [(ApprovalDecision, &str); 4] = [
    (ApprovalDecision::Accept, "Approve"),
    (ApprovalDecision::AcceptForSession, "Always allow this session"),
    (ApprovalDecision::Decline, "Decline"),
    (ApprovalDecision::Cancel, "Cancel"),
];

/// A goal's text, in code points, a cut ending in "…" (`clip_text`). A list's objective and any phase are labels: list_sessions never
/// trims its result, and an objective runs to 4 000 characters and past (Grok sets no limit). A detail keeps an objective whole up to
/// Claude's and Codex's own limit (the host's `MAX_GOAL_OBJECTIVE_CHARS`) and a last check up to 2 000: bounded so, the goal can stay
/// among the fields [`fit_detail`] never cuts.
const GOAL_LABEL_CHARS: i64 = 200;
const GOAL_OBJECTIVE_CHARS: i64 = 4_000;
const GOAL_CHECK_CHARS: i64 = 2_000;

rt::string_enum! {
    /// [`SessionView::kind`].
    pub enum SessionViewKind { Chat = "chat", Terminal = "terminal" }
}

rt::string_enum! {
    /// Why a session reads as it does: the activity ladder's rung (`Unknown` is reported as none), a chat with no turn yet, or an
    /// exited terminal.
    pub enum SessionReason {
        Approval = "approval",
        Question = "question",
        Error = "error",
        Starting = "starting",
        Running = "running",
        GoalContinuing = "goal-continuing",
        PlanReady = "plan-ready",
        BackgroundWorking = "background-working",
        Monitoring = "monitoring",
        Completed = "completed",
        Unknown = "unknown",
        New = "new",
        Exited = "exited",
    }
}

impl From<ChatActivityRung> for SessionReason {
    fn from(rung: ChatActivityRung) -> Self {
        match rung {
            ChatActivityRung::Approval => Self::Approval,
            ChatActivityRung::Question => Self::Question,
            ChatActivityRung::Error => Self::Error,
            ChatActivityRung::Starting => Self::Starting,
            ChatActivityRung::Running => Self::Running,
            ChatActivityRung::GoalContinuing => Self::GoalContinuing,
            ChatActivityRung::PlanReady => Self::PlanReady,
            ChatActivityRung::BackgroundWorking => Self::BackgroundWorking,
            ChatActivityRung::Monitoring => Self::Monitoring,
            ChatActivityRung::Completed => Self::Completed,
            ChatActivityRung::Unknown => Self::Unknown,
        }
    }
}

/// The provider's goal, where `reason` alone cannot tell "finished" from a goal that stopped short: every settled turn reads
/// "completed", whether the goal is paused, blocked or limited. `continuing` is the host's word (goals §4.7): the provider starts the
/// next turn by itself (a Codex goal), and `reason` reads "goal-continuing" between its turns. `held_for_update` (goals §5.7; true or
/// absent): an Orquester update paused the goal between two of its turns, and the agent host sets it going again by itself once it has
/// restarted: `paused` and still continuing, the GUI's "paused for update".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalView {
    pub objective: String,
    pub status: AgentGoalStatus,
    pub continuing: bool,
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub held_for_update: bool,
}

/// The fold's goal (an unfinished one, and a finished one where the provider's last update still carries it: Codex and Grok report a
/// met goal as `complete`) with every fact the GUI's chip shows, each only when the provider reported it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalDetailView {
    pub objective: String,
    pub status: AgentGoalStatus,
    pub continuing: bool,
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub held_for_update: bool,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<f64>,
    /// `Some(None)`: the provider reported a goal without a budget.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at: Option<String>,
}

/// The chat session a session was forked from, delegated by or opened by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLineageView {
    pub parent_session_id: String,
    pub relation: ThreadLineageRelation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_turn_id: Option<String>,
}

/// [`SessionChatView::pending`]: whether the chat waits on an approval, or on an answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFlags {
    pub approvals: bool,
    pub questions: bool,
}

/// [`SessionView::chat`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChatView {
    pub session_status: ThreadSessionStatus,
    pub account_id: String,
    /// The chat's Agent Profile (spec 2026-10-18), `None` = Global; its `name` absent once the profile is gone.
    pub profile: Option<ProfileRef>,
    pub latest_turn: Option<LatestTurnSummary>,
    pub pending: PendingFlags,
    pub plan_ready: bool,
    pub background_liveness: Option<BackgroundLiveness>,
    pub goal: Option<GoalView>,
}

/// [`SessionView::terminal`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTerminalView {
    pub status: SessionStatus,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// True or absent.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub legacy_agent: bool,
}

/// A session as a list shows it: exactly one of `chat` and `terminal` is set, by `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub id: String,
    pub kind: SessionViewKind,
    pub agent: String,
    pub title: String,
    pub project: ProjectRef,
    pub cwd: String,
    pub created_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub order: i64,
    pub status: SessionActivityState,
    pub attention: Option<SessionAttention>,
    pub needs_attention_at: Option<String>,
    pub reason: Option<SessionReason>,
    /// The chat session this one was forked from, delegated by or opened by (spec 2026-10-14 §6); get_session lists children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<SessionLineageView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AgentAdapterId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<SessionChatView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<SessionTerminalView>,
}

/// The tool call an approval is about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalToolView {
    pub name: String,
    /// As the provider sent it, absent when it sent none; one over 4 096 characters of JSON is that text, cut.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::present")]
    pub input: Option<Value>,
}

/// An open approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalView {
    pub request_id: String,
    pub kind: ProviderRequestKind,
    pub created_at: String,
    /// The advertised decisions, else the default four; an empty `warning` is dropped.
    pub decisions: Vec<ApprovalOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ApprovalToolView>,
}

rt::string_enum! {
    /// [`PendingQuestionView::response_mode`]: the provider waits on the answer, or takes it as a message.
    pub enum QuestionResponseMode { Blocking = "blocking", Message = "message" }
}

/// One option of a [`QuestionView`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOptionView {
    pub label: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// One question of a [`PendingQuestionView`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionView {
    /// 1-based.
    pub index: i64,
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOptionView>,
    pub multi_select: bool,
    pub allow_custom_answer: bool,
    /// True or absent.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub is_secret: bool,
    /// True or absent.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub is_other: bool,
}

/// An open question request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestionView {
    pub request_id: String,
    pub created_at: String,
    pub response_mode: QuestionResponseMode,
    pub dismissible: bool,
    pub questions: Vec<QuestionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// [`SubagentView::usage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUsageView {
    #[serde(with = "rt::serde_ext::int")]
    pub total_tokens: i64,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// A subagent as get_session lists it; every optional field only when the host reported it. A workflow run is a coordinator (`kind:
/// "workflow"`: `workflow_name`, the run's `run_id`, its whole usage and `workflow`, its members' progress) followed by its members
/// (`kind: "workflow_agent"`, id `<coordinator>:wf:<slot>`: `parent_agent_id`, the slot as `agent_index`, its phase, and `attempt` once
/// retried). The run's script and transcript paths stay on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentView {
    pub id: String,
    pub kind: RuntimeSubagentKind,
    pub agent_kind: RuntimeSubagentAgentKind,
    pub title: Option<String>,
    pub status: RuntimeSubagentStatus,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub agent_index: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub phase_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_title: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SubagentUsageView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl FitRosterRow for SubagentView {
    fn id(&self) -> &str {
        &self.id
    }
    fn status(&self) -> &str {
        self.status.as_str()
    }
    fn parent_agent_id(&self) -> Option<&str> {
        self.parent_agent_id.as_deref()
    }
}

/// The latest proposed plan.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanView {
    pub plan_id: String,
    pub markdown: String,
    pub truncated: bool,
    pub actionable: bool,
}

/// The context meter: the raw counts as reported, and a percentage that stops at 100.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextWindowView {
    pub used_tokens: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<f64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub percent_used: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacts_automatically: Option<bool>,
}

/// [`SessionDetail::chat`]: [`SessionChatView`]'s fields, the goal in full, and the thread's settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetailChat {
    pub session_status: ThreadSessionStatus,
    pub account_id: String,
    pub profile: Option<ProfileRef>,
    pub latest_turn: Option<LatestTurnSummary>,
    pub pending: PendingFlags,
    pub plan_ready: bool,
    pub background_liveness: Option<BackgroundLiveness>,
    pub goal: Option<GoalDetailView>,
    pub model: String,
    /// The model's options by id.
    pub options: IndexMap<String, ProviderOptionSelectionValue>,
    pub runtime_mode: RuntimeMode,
    pub home: AccountHomeKind,
    pub active_turn_id: Option<String>,
    /// Turns are numbered by START ORDER (`turns.rs`), never by the sparse checkpoint list: this is the number control_session's rewind
    /// and get_turn_diff speak in.
    pub turn_count: i64,
    pub continue_after_restart: bool,
    pub supports: AgentSupports,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<ContextWindowView>,
}

/// [`SessionDetail::pending`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingRequestViews {
    pub approvals: Vec<PendingApprovalView>,
    pub questions: Vec<PendingQuestionView>,
}

/// A chat session in full: [`SessionView`]'s fields (never `terminal`), its `chat` extended, and what the thread snapshot adds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub id: String,
    pub kind: SessionViewKind,
    pub agent: String,
    pub title: String,
    pub project: ProjectRef,
    pub cwd: String,
    pub created_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub order: i64,
    pub status: SessionActivityState,
    pub attention: Option<SessionAttention>,
    pub needs_attention_at: Option<String>,
    pub reason: Option<SessionReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<SessionLineageView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AgentAdapterId>,
    pub chat: SessionDetailChat,
    pub pending: PendingRequestViews,
    pub subagents: Vec<SubagentView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanView>,
    /// A caller that returns the reply elsewhere takes it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<ThreadHeadReply>,
    /// True or absent: [`fit_detail`] left rows out.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub subagents_truncated: bool,
}

/// What the views read besides the session: [`build_view_context`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewContext {
    pub workspaces_dir: String,
    pub adapter_by_ref_id: IndexMap<String, AgentAdapterId>,
    pub account_label_by_id: IndexMap<String, String>,
    /// By adapter id, each block as the host's row carries it, unchecked: read it through `supports_from`.
    pub capabilities_by_adapter: IndexMap<String, Map<String, Value>>,
    /// Agent Profile names by id (empty when they cannot be read: a chat's profile is then reported by id alone).
    pub profile_name_by_id: IndexMap<String, String>,
}

/// The registry's adapters, the account labels, the providers' capabilities and the profile names. A read the daemon refuses leaves its
/// part empty; a request that cannot be made fails.
pub async fn build_view_context(api: &dyn DaemonApi) -> Result<ViewContext> {
    let mut ctx = ViewContext { workspaces_dir: api.workspaces_dir(), ..Default::default() };
    let rows = |body: &Value, key: &str| body.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let registry = api.request(DaemonMethod::Get, "/api/registry", DaemonRequestOptions::default()).await?;
    if registry.status < 400 {
        for entry in rows(&registry.body, "agents") {
            if let (Some(id), Some(adapter)) = (get_str(&entry, &["id"]), get_str(&entry, &["chat", "adapter"]).and_then(AgentAdapterId::from_name)) {
                ctx.adapter_by_ref_id.insert(id.to_owned(), adapter);
            }
        }
    }
    let accounts = api.request(DaemonMethod::Get, "/api/agent-accounts", DaemonRequestOptions::default()).await?;
    if accounts.status < 400 {
        for account in rows(&accounts.body, "accounts") {
            if let (Some(id), Some(label)) = (get_str(&account, &["id"]), get_str(&account, &["label"])) {
                ctx.account_label_by_id.insert(id.to_owned(), label.to_owned());
            }
        }
    }
    // The host's body, read field-wise by list_agents' own reader: an older host's degraded row reads as "no capabilities"
    // (`supports_from` answers false), never as a failure of get_session, send_message or create_session.
    let providers = api.request(DaemonMethod::Get, agent_chat_routes::PROVIDERS, DaemonRequestOptions::default()).await?;
    if providers.status < 400 {
        for (id, row) in provider_rows(&providers.body) {
            if let Some(capabilities) = row.capabilities {
                ctx.capabilities_by_adapter.insert(id, capabilities);
            }
        }
    }
    ctx.profile_name_by_id = profile_names(api).await;
    Ok(ctx)
}

fn session_reason(s: &SessionSummary) -> Option<SessionReason> {
    if s.kind != RegistryKind::AgentChat {
        return (s.status == SessionStatus::Exited).then_some(SessionReason::Exited);
    }
    let fresh = s.chat.chat_session_status.is_none_or(|status| status == ThreadSessionStatus::Idle);
    if fresh && s.chat.latest_turn.as_ref().and_then(Option::as_ref).is_none() {
        return Some(SessionReason::New);
    }
    Some(resolve_chat_activity(&s.chat).rung.into()).filter(|rung| *rung != SessionReason::Unknown)
}

fn summary_goal(s: &SessionSummary) -> Option<&AgentChatGoalSummary> {
    s.chat.goal.as_ref()?.as_ref()
}

/// The summary's goal, read as the GUI's tab marker reads it (`goalSummaryMarker`): the host reports only an unfinished one (goals
/// §4.7), and one without a usable objective, or a finished one, is none. A `paused` goal the host reports continuing is one an
/// Orquester update holds (goals §5.7, the GUI's `isGoalHeldForUpdate`): the host's own predicate needs an `active` goal otherwise.
fn goal_view(s: &SessionSummary) -> Option<GoalView> {
    let g = summary_goal(s).filter(|g| !g.objective.is_empty())?;
    if !is_unfinished_goal(Some(&AgentGoal::new(g.objective.as_str(), g.status))) {
        return None;
    }
    Some(GoalView {
        objective: clip_text(&g.objective, GOAL_LABEL_CHARS),
        status: g.status,
        continuing: g.continuing,
        held_for_update: g.continuing && g.status == AgentGoalStatus::Paused,
    })
}

/// The fold's goal on the snapshot, through `parse_thread_goal`: it is wire data. `None` once cleared, when a provider reports the end
/// as no goal (Claude's met or failed goal), when it does not read, and from a host that predates goals. `continuing` is the summary's,
/// the host's word, held to the snapshot's own status.
fn goal_detail_view(snap: &ThreadSnapshotPayload, summary_goal: Option<&AgentChatGoalSummary>) -> Option<GoalDetailView> {
    let g = parse_thread_goal(&to_value(snap.goal.as_ref()?.as_ref()?))?;
    // The summary trails the snapshot by a host poll (right after a `/goal pause` it can still say continuing) and the host's own
    // predicate needs an `active` goal, unless an Orquester update holds it (goals §5.7): then the host's reading is `paused` and
    // continuing, the summary's status `paused` too, as the GUI's `isGoalHeldForUpdate` asks.
    let said = summary_goal.is_some_and(|goal| goal.continuing);
    let held = said && g.status == AgentGoalStatus::Paused && summary_goal.is_some_and(|goal| goal.status == AgentGoalStatus::Paused);
    Some(GoalDetailView {
        objective: clip_text(&g.objective, GOAL_OBJECTIVE_CHARS),
        status: g.status,
        continuing: said && (g.status == AgentGoalStatus::Active || held),
        held_for_update: held,
        phase: g.phase.as_deref().map(|phase| clip_text(phase, GOAL_LABEL_CHARS)),
        rounds: g.rounds,
        last_check: g.last_check.as_deref().map(|check| clip_text(check, GOAL_CHECK_CHARS)),
        tokens_used: g.tokens_used,
        token_budget: g.token_budget,
        elapsed_ms: g.elapsed_ms,
        set_at: g.goal.set_at,
        updated_at: g.updated_at,
    })
}

/// A chat's [`SessionView::chat`].
fn chat_view(s: &SessionSummary, ctx: &ViewContext) -> SessionChatView {
    SessionChatView {
        session_status: s.chat.chat_session_status.unwrap_or(ThreadSessionStatus::Idle),
        account_id: s.account_id.clone().unwrap_or_else(|| SYSTEM_ACCOUNT_ID.to_owned()),
        profile: profile_ref(s.profile_id.as_ref().and_then(Option::as_deref), &ctx.profile_name_by_id),
        latest_turn: s.chat.latest_turn.clone().flatten(),
        pending: PendingFlags { approvals: s.chat.has_pending_approvals == Some(true), questions: s.chat.has_pending_user_input == Some(true) },
        plan_ready: s.chat.has_actionable_proposed_plan == Some(true),
        background_liveness: s.chat.background_liveness.flatten(),
        goal: goal_view(s),
    }
}

/// A summary as a list shows it.
pub fn session_view(s: &SessionSummary, ctx: &ViewContext) -> SessionView {
    let is_chat = s.kind == RegistryKind::AgentChat;
    let activity = s.activity.as_ref();
    SessionView {
        id: s.id.clone(),
        kind: if is_chat { SessionViewKind::Chat } else { SessionViewKind::Terminal },
        agent: s.ref_id.clone(),
        title: s.title.clone(),
        project: project_names_for(&s.project_path, &ctx.workspaces_dir),
        cwd: s.cwd.clone(),
        created_at: s.created_at.clone(),
        order: s.order,
        status: activity.map_or(SessionActivityState::Idle, |activity| activity.state),
        attention: activity.and_then(|activity| activity.attention),
        needs_attention_at: activity.and_then(|activity| activity.needs_attention_at.clone().flatten()),
        reason: session_reason(s),
        lineage: s.lineage.as_ref().map(|lineage| SessionLineageView {
            parent_session_id: lineage.parent_thread_id.clone(),
            relation: lineage.relation,
            forked_from_turn_id: lineage.forked_from.as_ref().map(|point| point.turn_id.clone()),
        }),
        adapter: ctx.adapter_by_ref_id.get(&s.ref_id).copied().filter(|_| is_chat),
        chat: is_chat.then(|| chat_view(s, ctx)),
        terminal: (!is_chat).then(|| SessionTerminalView { status: s.status, exit_code: s.exit_code, legacy_agent: s.kind == RegistryKind::Agent }),
    }
}

fn options_object(options: Option<&[ProviderOptionSelection]>) -> IndexMap<String, ProviderOptionSelectionValue> {
    options.unwrap_or_default().iter().map(|o| (o.id.clone(), o.value.clone())).collect()
}

fn raw_request_activity<'a>(items: &'a [ThreadItem], activity_kind: &str, request_id: &str) -> Option<&'a ThreadActivityItem> {
    items
        .iter()
        .rev()
        .filter_map(|item| ThreadItem::as_activity(item).map(AsRef::as_ref))
        .find(|item| item.activity_kind == activity_kind && get_str(&item.payload, &["requestId"]) == Some(request_id))
}

fn bounded_json(value: &Value, max_chars: usize) -> Value {
    let text = stringify(value);
    if str16::len(&text) <= max_chars { value.clone() } else { cap_text(&text, max_chars as i64).text.into() }
}

/// The snapshot's open approvals.
pub fn pending_approval_views(snap: &ThreadSnapshotPayload) -> Vec<PendingApprovalView> {
    let default_decisions = || {
        let option = |(decision, label): (ApprovalDecision, &str)| ApprovalOption { decision, label: label.to_owned(), warning: None, origin: rt::Origin::new() };
        DEFAULT_APPROVAL_DECISIONS.map(option).to_vec()
    };
    let capped = |text: &Option<String>, max| non_empty(text.as_deref()).map(|text| cap_text(text, max).text.to_owned());
    snap.pending
        .approvals
        .iter()
        .map(|a| {
            let args = raw_request_activity(&snap.items, "approval.requested", &a.request_id).and_then(|raw| get(&raw.payload, &["args"]));
            let mut decisions = a.options.clone().filter(|options| !options.is_empty()).unwrap_or_else(default_decisions);
            for option in &mut decisions {
                option.warning = option.warning.take().filter(|warning| !warning.is_empty());
            }
            PendingApprovalView {
                request_id: a.request_id.clone(),
                kind: a.request_kind,
                created_at: a.created_at.clone(),
                decisions,
                detail: capped(&a.detail, 4096),
                reason: capped(&a.reason, 1024),
                app_name: a.app_name.clone().filter(|name| !name.is_empty()),
                tool: args.and_then(|args| {
                    let name = get_str(args, &["toolName"])?.to_owned();
                    Some(ApprovalToolView { name, input: args.get("input").map(|input| bounded_json(input, 4096)) })
                }),
            }
        })
        .collect()
}

/// The snapshot's open questions.
pub fn pending_question_views(snap: &ThreadSnapshotPayload) -> Vec<PendingQuestionView> {
    snap.pending
        .user_inputs
        .iter()
        .map(|q| {
            let raw = raw_request_activity(&snap.items, "user-input.requested", &q.request_id);
            let raw_questions = raw.and_then(|raw| get(&raw.payload, &["questions"])?.as_array()).map(Vec::as_slice).unwrap_or_default();
            let questions = q.questions.iter().enumerate().map(|(i, question)| {
                let rq = raw_questions.iter().find(|r| get_str(r, &["id"]) == Some(&question.id)).or_else(|| raw_questions.get(i));
                let flagged = |key: &str| truthy_opt(rq.and_then(|rq| rq.get(key)));
                QuestionView {
                    index: i as i64 + 1,
                    id: question.id.clone(),
                    header: question.header.clone(),
                    question: question.question.clone(),
                    options: question
                        .options
                        .iter()
                        .map(|o| QuestionOptionView { label: o.label.clone(), description: o.description.clone(), value: o.value.clone() })
                        .collect(),
                    multi_select: question.multi_select == Some(true),
                    allow_custom_answer: question.allow_custom_answer != Some(false),
                    is_secret: flagged("isSecret"),
                    is_other: flagged("isOther"),
                }
            });
            PendingQuestionView {
                request_id: q.request_id.clone(),
                created_at: q.created_at.clone(),
                response_mode: match q.response_mode {
                    Some(UserInputResponseMode::Message) => QuestionResponseMode::Message,
                    None => QuestionResponseMode::Blocking,
                },
                dismissible: q.dismissible,
                questions: questions.collect(),
                turn_id: q.turn_id.clone().flatten().filter(|id| !id.is_empty()),
            }
        })
        .collect()
}

/// The latest proposed plan. `actionable` is judged on the snapshot with the host's rule ([`proposed_plan`]), never on the summary's
/// flag, which trails it by one poll: right after implement_plan that flag still says yes.
fn plan_view(snap: &ThreadSnapshotPayload) -> Option<PlanView> {
    let plan = proposed_plan(&snap.items)?;
    let p = &plan.item.payload;
    let md = cap_text(get_str(p, &["planMarkdown"]).unwrap_or_default(), VIEW_TEXT_CAP as i64);
    Some(PlanView {
        plan_id: get_str(p, &["planId"]).unwrap_or(&plan.item.id).to_owned(),
        markdown: md.text.to_owned(),
        // The snapshot is slimmed on the wire (§5.6): a plan over 16 KiB of UTF-8 arrives already cut, `truncated` on its payload.
        truncated: md.truncated || get_bool(p, &["truncated"]) == Some(true),
        actionable: plan.actionable,
    })
}

/// A subagent's text as a view shows it: at most `SUBAGENT_TEXT_CHARS` code points, a cut ending in "…"; none when absent or empty.
fn subagent_text(text: Option<&str>) -> Option<String> {
    non_empty(text).map(|text| clip_text(text, SUBAGENT_TEXT_CHARS))
}

fn subagent_view(r: &RuntimeSubagent, progress: &IndexMap<String, WorkflowProgress>) -> SubagentView {
    let kept = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let w = workflow_fields(r, progress);
    SubagentView {
        id: r.id.clone(),
        kind: r.kind,
        agent_kind: r.agent_kind,
        title: Some(clip_text(&r.title, SUBAGENT_TEXT_CHARS)),
        status: r.status,
        started_at: r.started_at.clone(),
        completed_at: r.completed_at.clone(),
        model: kept(&r.model),
        effort: kept(&r.effort),
        progress: subagent_text(r.progress.as_deref()),
        last_tool_name: kept(&r.last_tool_name),
        parent_agent_id: kept(&w.parent_agent_id),
        agent_index: r.agent_index,
        phase_index: w.phase_index,
        phase_title: subagent_text(r.phase_title.as_deref()),
        attempt: w.attempt,
        workflow_name: kept(&w.workflow_name),
        run_id: r.run_handles.as_ref().and_then(|handles| kept(&handles.run_id)),
        workflow: w.workflow,
        usage: r.usage.as_ref().map(|u| SubagentUsageView { total_tokens: u.total_tokens, tool_uses: u.tool_uses, duration_ms: u.duration_ms }),
        result: subagent_text(r.result.as_deref()),
        error: subagent_text(r.error.as_deref()),
    }
}

/// `text` cut from its end, on a code-point boundary, until its JSON (with its `truncated` flag turning true, which saves a byte of its
/// own: "false" → "true") is at least `need` bytes smaller; `None` when there is nothing to cut. A text is never marked cut that was
/// not.
fn cut_text(text: &str, truncated: bool, need: i64) -> Option<(String, i64)> {
    let flip = i64::from(!truncated);
    let cut = cut_tail(text, 1.max(need - flip));
    (cut.head.len() < text.len()).then(|| (cut.head.to_owned(), cut.saved + flip))
}

/// `detail` within `budget` bytes of JSON. First its subagent list: settled rows go first, then live ones, each first seen first
/// (read_transcript's rule, `fit_roster`), and `subagents_truncated` says so. Then, when the detail is still over (a plan and a reply of
/// 16 384 wide characters can pass the cap on their own), the last reply's text and after it the plan's markdown are cut by bytes from
/// their end, on a code-point boundary, each marked `truncated`. It stops as soon as the detail fits, and every other field stays whole:
/// a detail whose requests alone pass the budget still does (`ok()`'s last resort then cuts it). Pure, and linear: each row is measured
/// once, the rest of the detail at most twice, and a text is walked once, over the tail it loses.
pub fn fit_detail(mut detail: SessionDetail, budget: i64) -> SessionDetail {
    let subagents = std::mem::take(&mut detail.subagents);
    let rows = sized(&subagents);
    let mut frame = result_bytes(&detail);
    let mut listed = fit_roster(&rows, budget - frame);
    if listed.trimmed {
        detail.subagents_truncated = true;
        frame = result_bytes(&detail);
        listed = fit_roster(&rows, budget - frame);
    }
    let mut over = frame + listed.bytes - budget;
    detail.subagents = if detail.subagents_truncated { listed.rows.into_iter().cloned().collect() } else { subagents };
    if over > 0
        && let Some(reply) = &mut detail.last_reply
        && let Some((text, saved)) = cut_text(&reply.text, reply.truncated, over)
    {
        reply.text = text;
        reply.truncated = true;
        over -= saved;
    }
    if over > 0
        && let Some(plan) = &mut detail.plan
        && let Some((markdown, _)) = cut_text(&plan.markdown, plan.truncated, over)
    {
        plan.markdown = markdown;
        plan.truncated = true;
    }
    detail
}

/// The latest settled turn's answer, as the parent's timeline shows it (`last_reply_of`, the rule the host's thread head applies: the
/// re-emitted Claude copies left out). `cap`: the most characters the text keeps, 16 384 when `None`.
pub fn last_reply(snap: &ThreadSnapshotPayload, cap: Option<usize>) -> Option<ThreadHeadReply> {
    last_reply_of(snap, cap.unwrap_or(VIEW_TEXT_CAP))
}

/// A head's last reply (read with `reply_chars` ≥ `cap`) within `cap` characters (16 384 when `None`): the same text and flag as
/// [`last_reply`] over the snapshot of the same `seq`, since a cut of a cut at the larger cap is the cut at the smaller.
pub fn reply_within(reply: Option<&ThreadHeadReply>, cap: Option<usize>) -> Option<ThreadHeadReply> {
    let reply = reply?;
    let capped = cap_text(&reply.text, cap.unwrap_or(VIEW_TEXT_CAP) as i64);
    Some(ThreadHeadReply {
        turn_id: reply.turn_id.clone(),
        text: capped.text.to_owned(),
        truncated: reply.truncated || capped.truncated,
        completed_at: reply.completed_at.clone(),
    })
}

fn latest_context_window(items: &[ThreadItem]) -> Option<ContextWindowView> {
    let rows = items.iter().rev().filter_map(ThreadItem::as_activity).filter(|item| item.activity_kind == "context-window.updated");
    // A row without a usable reading reaches the snapshot on purpose and every reader walks past it, as the GUI's meter does
    // (`isResolvableContextWindowActivity`, agent-host/ingestion/coalesce).
    for item in rows {
        let u = &item.payload;
        let Some(used_tokens) = get_num(u, &["usedTokens"]).filter(|used| used.is_finite() && *used >= 0.0) else { continue };
        let max_tokens = get_num(u, &["maxTokens"]).filter(|max| *max > 0.0);
        return Some(ContextWindowView {
            used_tokens,
            max_tokens,
            // A reading can run past its window (a compaction lagging the turn); the percentage stops at 100 like the GUI's ring, and the
            // raw counts stay as reported.
            percent_used: max_tokens.map(|max| num::round_i64(used_tokens / max * 100.0).min(100)),
            compacts_automatically: get_bool(u, &["compactsAutomatically"]),
        });
    }
    None
}

/// The full detail of a chat session: the summary, its thread snapshot and the catalogue context.
pub async fn chat_detail(api: &dyn DaemonApi, session_id: &str) -> Result<SessionDetail> {
    let summary = require_chat_session(api, session_id).await?;
    let (snap, ctx) = rt::promise::finish2(read_thread(api, session_id), build_view_context(api)).await?;
    Ok(session_detail(&summary, &snap, &ctx))
}

/// A chat's detail, fitted to a tool result. `s` is a chat's summary.
pub fn session_detail(s: &SessionSummary, snap: &ThreadSnapshotPayload, ctx: &ViewContext) -> SessionDetail {
    let base = session_view(s, ctx);
    let chat = base.chat.unwrap_or_else(|| chat_view(s, ctx));
    let head = &snap.head;
    let label = if head.account_id.is_empty() { Some("System") } else { ctx.account_label_by_id.get(&head.account_id).map(String::as_str) };
    let roster = grouped_roster(&snap.roster);
    let detail = SessionDetail {
        id: base.id,
        kind: base.kind,
        agent: base.agent,
        title: base.title,
        project: base.project,
        cwd: base.cwd,
        created_at: base.created_at,
        order: base.order,
        status: base.status,
        attention: base.attention,
        needs_attention_at: base.needs_attention_at,
        reason: base.reason,
        lineage: base.lineage,
        adapter: base.adapter,
        chat: SessionDetailChat {
            session_status: chat.session_status,
            account_id: chat.account_id,
            profile: chat.profile,
            latest_turn: chat.latest_turn,
            pending: chat.pending,
            plan_ready: chat.plan_ready,
            background_liveness: chat.background_liveness,
            goal: goal_detail_view(snap, summary_goal(s)),
            model: head.model_selection.model.clone(),
            options: options_object(head.model_selection.options.as_deref()),
            runtime_mode: head.runtime_mode,
            home: head.home,
            active_turn_id: head.session.active_turn_id.clone(),
            turn_count: started_turns(&snap.turns).len() as i64,
            continue_after_restart: head.continue_after_restart.is_some(),
            supports: supports_from(ctx.capabilities_by_adapter.get(head.adapter.as_str())),
            account_label: non_empty(label).map(str::to_owned),
            last_error: head.session.last_error.clone().filter(|error| !error.is_empty()),
            context_window: latest_context_window(&snap.items),
        },
        pending: PendingRequestViews { approvals: pending_approval_views(snap), questions: pending_question_views(snap) },
        subagents: roster.rows.iter().map(|r| subagent_view(r, &roster.progress)).collect(),
        plan: plan_view(snap),
        last_reply: last_reply(snap, None),
        subagents_truncated: false,
    };
    fit_detail(detail, SESSION_DETAIL_BYTES)
}

// Content omitted (unified MCP design 2026-10-15 §13 a)

/// Where the content a metadata read left out can be asked for.
pub const CONTENT_OMITTED_HINT: &str = "read_transcript asks for content access";

/// `value` as the JSON object it is written as.
fn object_of(value: &impl Serialize) -> Map<String, Value> {
    match to_value(value) {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// Leaves of `chat.goal` its texts (objective, phase, last check) out: status and counters only.
fn goal_without_text(chat: Option<&mut Value>) {
    if let Some(goal) = chat.and_then(|chat| chat.get_mut("goal")?.as_object_mut()) {
        for text in ["objective", "phase", "lastCheck"] {
            delete(goal, text);
        }
    }
}

/// A list row as a chat caller without content rights for its project reads it (§13 a): the goal's objective, words a user or an agent
/// wrote, is left out; everything else on a row is metadata.
pub fn row_without_content(view: &SessionView) -> Map<String, Value> {
    let mut row = object_of(view);
    goal_without_text(row.get_mut("chat"));
    row.insert("contentOmitted".into(), true.into());
    row
}

/// A chat's detail as a metadata read returns it to a caller without content rights for its project (§13 a): status, settings, the
/// pending-request counts, plan presence, the subagent roster and the context meter stay; the last reply, the plan's text, the requests'
/// texts, the subagents' texts and the goal's texts go.
pub fn detail_without_content(detail: &SessionDetail) -> Map<String, Value> {
    let mut rest = object_of(detail);
    for key in ["lastReply", "plan", "pending", "subagents", "subagentsTruncated"] {
        delete(&mut rest, key);
    }
    goal_without_text(rest.get_mut("chat"));
    rest.insert("pending".into(), json!({ "approvals": detail.pending.approvals.len(), "questions": detail.pending.questions.len() }));
    if let Some(plan) = &detail.plan {
        rest.insert("plan".into(), json!({ "planId": plan.plan_id, "actionable": plan.actionable }));
    }
    let row = |subagent: &SubagentView| {
        let mut row = object_of(subagent);
        for key in ["title", "progress", "result", "error", "phaseTitle", "workflow"] {
            delete(&mut row, key);
        }
        Value::Object(row)
    };
    rest.insert("subagents".into(), detail.subagents.iter().map(row).collect());
    if detail.subagents_truncated {
        rest.insert("subagentsTruncated".into(), true.into());
    }
    rest
}

#[cfg(test)]
#[path = "views_test.rs"]
mod views_test;
