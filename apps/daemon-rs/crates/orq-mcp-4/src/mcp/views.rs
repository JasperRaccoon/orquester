//! Port of apps/daemon/src/mcp/views.ts
//!
//! A view's fields are in the order TS writes them: its JSON key order.
use super::profiles::ProfileRef;
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::activity_ladder::ChatActivityRung;
use orq_api_5::api_pkg::{SessionActivityState, SessionAttention, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, AgentGoalStatus, ApprovalDecision, ApprovalOption, BackgroundLiveness, LatestTurnSummary, ProviderOptionSelectionValue,
    ProviderRequestKind, RuntimeMode, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus, ThreadHeadReply, ThreadLineageRelation,
    ThreadSessionStatus, ThreadSnapshotPayload,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::result::MAX_RESULT_BYTES;
use orq_mcp_2::mcp::addressing::ProjectRef;
use orq_mcp_3::mcp::agents::AgentSupports;
use orq_mcp_3::mcp::transcript::{FitRosterRow, WorkflowProgress};
use rt::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
    todo!()
}

/// A summary as a list shows it.
pub fn session_view(s: &SessionSummary, ctx: &ViewContext) -> SessionView {
    todo!()
}

/// The snapshot's open approvals.
pub fn pending_approval_views(snap: &ThreadSnapshotPayload) -> Vec<PendingApprovalView> {
    todo!()
}

/// The snapshot's open questions.
pub fn pending_question_views(snap: &ThreadSnapshotPayload) -> Vec<PendingQuestionView> {
    todo!()
}

/// `detail` within `budget` bytes of JSON. First its subagent list: settled rows go first, then live ones, each first seen first
/// (read_transcript's rule, `fit_roster`), and `subagents_truncated` says so. Then, when the detail is still over (a plan and a reply of
/// 16 384 wide characters can pass the cap on their own), the last reply's text and after it the plan's markdown are cut by bytes from
/// their end, on a code-point boundary, each marked `truncated`. It stops as soon as the detail fits, and every other field stays whole:
/// a detail whose requests alone pass the budget still does (`ok()`'s last resort then cuts it). Pure, and linear: each row is measured
/// once, the rest of the detail at most twice, and a text is walked once, over the tail it loses.
pub fn fit_detail(detail: SessionDetail, budget: i64) -> SessionDetail {
    todo!()
}

/// The latest settled turn's answer, as the parent's timeline shows it (`last_reply_of`, the rule the host's thread head applies: the
/// re-emitted Claude copies left out). `cap`: the most characters the text keeps, 16 384 when `None`.
pub fn last_reply(snap: &ThreadSnapshotPayload, cap: Option<usize>) -> Option<ThreadHeadReply> {
    todo!()
}

/// A head's last reply (read with `reply_chars` ≥ `cap`) within `cap` characters (16 384 when `None`): the same text and flag as
/// [`last_reply`] over the snapshot of the same `seq`, since a cut of a cut at the larger cap is the cut at the smaller.
pub fn reply_within(reply: Option<&ThreadHeadReply>, cap: Option<usize>) -> Option<ThreadHeadReply> {
    todo!()
}

/// The full detail of a chat session: the summary, its thread snapshot and the catalogue context.
pub async fn chat_detail(api: &dyn DaemonApi, session_id: &str) -> Result<SessionDetail> {
    todo!()
}

/// A chat's detail, fitted to a tool result. `s` is a chat's summary.
pub fn session_detail(s: &SessionSummary, snap: &ThreadSnapshotPayload, ctx: &ViewContext) -> SessionDetail {
    todo!()
}

// Content omitted (unified MCP design 2026-10-15 §13 a)

/// Where the content a metadata read left out can be asked for.
pub const CONTENT_OMITTED_HINT: &str = "read_transcript asks for content access";

/// A list row as a chat caller without content rights for its project reads it (§13 a): the goal's objective, words a user or an agent
/// wrote, is left out; everything else on a row is metadata.
pub fn row_without_content(view: &SessionView) -> Map<String, Value> {
    todo!()
}

/// A chat's detail as a metadata read returns it to a caller without content rights for its project (§13 a): status, settings, the
/// pending-request counts, plan presence, the subagent roster and the context meter stay; the last reply, the plan's text, the requests'
/// texts, the subagents' texts and the goal's texts go.
pub fn detail_without_content(detail: &SessionDetail) -> Map<String, Value> {
    todo!()
}
