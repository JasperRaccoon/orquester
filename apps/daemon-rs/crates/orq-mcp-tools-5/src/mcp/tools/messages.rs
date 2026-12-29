//! Port of apps/daemon/src/mcp/tools/messages.ts
//!
//! Catalog family module `messages` (Conversation:
//! `create_session`, `send_message`).
//!
//! The agent-to-agent conversation: `create_session` opens a chat (for a chat caller as its `opened` child or its `delegate` task,
//! `agent_created`) and `send_message` talks to one, each with a reply mode: `wait` returns the final reply of the turn that
//! accepts the message, `notify` (chat only) delivers it later as a new message, `none` is fire and forget. Reply-requesting messages
//! go through the reply-subscription routes (socket-only): persisted before posting and bound to the turn that accepts them.
//!
//! The steer-and-await path (`dispatch_turn` with `wait`, `await_turn`) serves an old agent host's `thread_send {wait}` alias;
//! `reply: "none"` is `dispatch_turn` without the wait.
use super::{object_of, row, set, set_text, spread};
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::waits::as_waiter;
use orq_api_5::api_pkg::{
    AgentConversationHome, ApprovalPreviewFieldRow, ApprovalPreviewSection, CreateSessionRequest, RegistryKind, SessionStatus,
    SessionSummary, ToolsetId,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AdapterGoalCommand, AgentAdapterId, AgentChatCommandName, AgentGoalStatus, AttachmentRef, ComposerContextRecord, CreateAgentChatLineage,
    CreateAgentChatRelation, CreateAgentChatResume, CreateAgentChatSessionFields, GOAL_ACTIVITY_KIND, GOAL_COMMAND_FAILED_ACTIVITY_KIND,
    GOAL_STATUS_ACTIVITY_KIND, InteractionMode, CausedBy, MAX_TURN_INPUT_CHARS, ModelSelection, ProviderModel, ProviderOptionSelectionValue, ReplyNoticeKind,
    ReplyWaitNotifyReason, ReplyWaitResponse, ReplyWaitTurnState, RuntimeMode, SETTLED_TURN_STATES, THREAD_MESSAGE_OVERHEAD_CHARS, TURN_NOT_IDLE, ThreadGoal,
    ThreadHeadQuery, ThreadItem, ThreadLineageRelation, ThreadMessageOrigin, ThreadMessageRole, ThreadReplyMode, ThreadSessionStatus, ThreadSnapshotPayload,
    ThreadToolRelation, TurnState, UNTRUSTED_NOTICE, WAIT_CYCLE, agent_chat_routes, build_plan_implementation_prompt, default_runtime_mode_for,
    is_goal_command_text, is_hidden_goal_change, parse_goal_support, parse_goal_updated_payload, reply_notice_text, resolve_launch_model,
    thread_message_context,
};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonChatBoxTarget, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, fit_json_bytes, result_bytes, to_safe_tool_error};
use orq_mcp_2::mcp::addressing::{caller_host_path, canonical_project, real_path_in_sandbox, resolve_project};
use orq_mcp_2::mcp::attachments::{ATTACHMENT_INPUT_SCHEMA, AttachmentInput, MAX_ATTACHMENTS, UploadInlineAttachmentsOptions, upload_inline_attachments};
use orq_mcp_3::mcp::agents::{
    AgentView, LoadAgentsOptions, ModelSelectionInput, find_agent, find_model, load_agents, resolve_model_selection, supports_from, validate_account_id,
};
use orq_mcp_3::mcp::transcript::proposed_plan;
use orq_mcp_4::mcp::profiles::{ResolvedProfile, resolve_profile_arg};
use orq_mcp_4::mcp::reads::{SendCommandOptions, list_sessions, read_session, read_thread, read_thread_head, require_chat_session, send_command};
use orq_mcp_4::mcp::views::{PendingRequestViews, SessionDetail, build_view_context, chat_detail, fit_detail};
use orq_mcp_5::mcp::wait::{
    Off, TurnBaseline, TurnOutcome, WaitForTurnOptions, WaitWhileWorkingOptions, WorkState, await_reply_subscription, pause, remaining_from, turn_baseline,
    wait_for_turn, wait_while_working,
};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, MUTATING, OrquesterTool, PerCall, ProvenanceOptions, ScopeClaim, ScopeContext, ScopeReads,
    ScopeSelf, ThreadCaller, Tier, ToolSpec, define_tool,
};
use orq_mcp_gate_1::mcp::gate::turn_policy::{NEW_SESSION, opened_thread_runtime_mode, runtime_modes_up_to};
use orq_mcp_tools_1::mcp::tools::boxes::{ACCOUNT_SPEND, BOX_ACCOUNT_PIN, BoxAccountExposure, box_account_card, exposed_box, require_box_account_card};
use orq_mcp_tools_3::mcp::tools::session_access::{SessionCardMore, agent_label, chat_thread_ref, session_card, session_claim};
use orq_mcp_tools_3::mcp::tools::sessions::{MAX_RUNNING_SESSIONS_PER_PROJECT, OPTIONS_SCHEMA, RUNTIME_MODE_SCHEMA};
use rt::json::{self, Map, Value};
use rt::path::{is_absolute, relative, resolve};
use rt::promise::Deferred;
use rt::time::monotonic_ms;
use rt::{Promise, Result, crypto, date, fs, str16};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use zod::z;

/// How long a needs-input the snapshot contradicts waits for the summary to move before looking again anyway: just past one host poll
/// (`SUMMARY_POLL_INTERVAL_MS`, 1.5 s, `agent_chat/summary.rs`). The session's next bus event normally ends the wait first.
const STALE_RECHECK_MS: f64 = 2_000.0;
/// How long send_message waits for the answer to a `/goal` the host runs itself, counted from when the session is up (the
/// host starts one first when there is none: after stop_session, a host restart, an account switch) and never past the call's timeout:
/// Codex's own deadline for the command (`CODEX_GOAL_COMMAND_MS`, 10 s) with room to spare. A command that changes nothing (a pause of
/// a paused goal) writes no row.
const GOAL_ANSWER_WAIT_MS: f64 = 15_000.0;
/// Once a goal update has landed, how long the rest of the same command gets: replacing a goal writes "cleared", then "set". Also the
/// whole window of a command the goal already makes a no-op (`goal_command_changes_nothing`).
const GOAL_ANSWER_SETTLE_MS: f64 = 500.0;
/// How soon the thread is read again when nothing about the session moved: a status answer moves no summary field.
const GOAL_ANSWER_RECHECK_MS: f64 = 1_000.0;
/// The most an answer takes, in UTF-8 bytes of its JSON: a status quotes an objective of up to 4 000 characters.
const GOAL_ANSWER_BYTES: i64 = 8_192;
const GOAL_NO_ANSWER_HINT: &str = "No answer came: the command changed nothing (the goal was already so), or the host is still on it. session.chat.goal is the goal as it stands; read_transcript shows an answer that lands later.";

// --- The send path ---

/// What a request open on its user is told by: `approval r1 and question q1`, and the refusal's detail.
fn open_requests(snap: &ThreadSnapshotPayload) -> Option<(String, Map<String, Value>)> {
    let (approvals, questions) = (&snap.pending.approvals, &snap.pending.user_inputs);
    if approvals.is_empty() && questions.is_empty() {
        return None;
    }
    let approval = approvals.iter().map(|a| format!("approval {}", a.request_id));
    let question = questions.iter().map(|q| format!("question {}", q.request_id));
    let open = approval.chain(question).collect::<Vec<_>>().join(" and ");
    let mut detail = Map::new();
    set(&mut detail, "approvals", approvals.iter().map(|a| &a.request_id).collect::<Vec<_>>());
    set(&mut detail, "questions", questions.iter().map(|q| &q.request_id).collect::<Vec<_>>());
    Some((open, detail))
}

/// The send preconditions the GUI applies, and the snapshot they were checked on. An open request holds back every message
/// but a `/goal` the host runs itself (`host_goal`): that one starts no turn, so it
/// cannot steer the agent past the request, and pausing or clearing the goal is what a user may want most while an approval waits.
async fn ready_to_send(api: &dyn DaemonApi, summary: &SessionSummary, host_goal: bool) -> Result<ThreadSnapshotPayload> {
    let snap = read_thread(api, &summary.id).await?;
    if host_goal {
        return Ok(snap);
    }
    if let Some((open, detail)) = open_requests(&snap) {
        let dismiss = if snap.pending.user_inputs.iter().any(|q| q.dismissible) { "; a dismissible question may be dismissed" } else { "" };
        let message = format!(
            "Answer the agent first: it is waiting on {open} (respond_to_request{dismiss}). get_session shows the details; reply \"wait\" queues the message behind them instead."
        );
        return Err(ToolError::with_detail("PENDING_REQUEST", message, detail).into());
    }
    Ok(snap)
}

/// The turn a message posts.
struct TurnBody {
    input: String,
    attachments: Vec<AttachmentRef>,
    interaction_mode: InteractionMode,
    context: Vec<ComposerContextRecord>,
    caused_by: Option<CausedBy>,
}

impl TurnBody {
    fn new(input: impl Into<String>, interaction_mode: InteractionMode) -> Self {
        Self { input: input.into(), attachments: vec![], interaction_mode, context: vec![], caused_by: None }
    }

    /// The `turn` command's body.
    fn command(&self) -> Map<String, Value> {
        let mut body = Map::new();
        set(&mut body, "input", &self.input);
        if !self.attachments.is_empty() {
            set(&mut body, "attachments", &self.attachments);
        }
        set(&mut body, "interactionMode", self.interaction_mode);
        if !self.context.is_empty() {
            set(&mut body, "context", &self.context);
        }
        if let Some(caused_by) = &self.caused_by {
            set(&mut body, "causedBy", caused_by);
        }
        body
    }
}

rt::string_enum! {
    /// What a send came to: a turn's outcome, `sent` without a wait, or `goal` for a `/goal` the host ran.
    enum SendOutcome {
        Completed = "completed",
        NeedsInput = "needs-input",
        PlanReady = "plan-ready",
        Interrupted = "interrupted",
        Failed = "failed",
        Timeout = "timeout",
        Sent = "sent",
        Goal = "goal",
    }
}

impl From<TurnOutcome> for SendOutcome {
    fn from(outcome: TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Completed => Self::Completed,
            TurnOutcome::NeedsInput => Self::NeedsInput,
            TurnOutcome::PlanReady => Self::PlanReady,
            TurnOutcome::Interrupted => Self::Interrupted,
            TurnOutcome::Failed => Self::Failed,
            TurnOutcome::Timeout => Self::Timeout,
        }
    }
}

/// A [`SendResult`] without its session.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendHead {
    seq: i64,
    outcome: SendOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<String>,
    /// True or absent.
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    reply_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<String>,
    /// True or absent.
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    answer_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<PendingRequestViews>,
}

impl SendHead {
    fn new(seq: i64, outcome: SendOutcome, session: &SessionDetail) -> Self {
        let pending = (!session.pending.approvals.is_empty() || !session.pending.questions.is_empty()).then(|| session.pending.clone());
        Self { seq, outcome, turn_id: None, reply: None, reply_truncated: false, answer: None, answer_truncated: false, hint: None, pending }
    }

    /// What the rest of the result leaves the detail: `{…, "session":{}}` less the two bytes of that empty object.
    fn detail_budget(&self) -> i64 {
        let mut beside = object_of(self);
        set(&mut beside, "session", Map::new());
        MAX_RESULT_BYTES - (result_bytes(&beside) - 2)
    }
}

#[derive(Serialize)]
struct SendResult {
    #[serde(flatten)]
    head: SendHead,
    session: SessionDetail,
}

/// Post the turn and, with `wait_ms`, block; the result is read from the fresh snapshot. `checked` is the snapshot the
/// send was checked on. The baseline is the summary read right before the POST: the checks, the catalogue read and the uploads take
/// time, and a turn that ended meanwhile must not read as this message's outcome.
async fn dispatch_turn(ctx: &ScopeContext, session_id: &str, checked: &ThreadSnapshotPayload, body: &TurnBody, wait_ms: Option<f64>) -> Result<SendResult> {
    let api = &*ctx.api;
    let summary = require_chat_session(api, session_id).await?;
    let baseline = turn_baseline(&summary);
    let over = turns_over_before(checked, &summary);
    let seq = send_command(api, session_id, AgentChatCommandName::Turn, body.command(), SendCommandOptions::default()).await?.seq;
    let (outcome, session) = match wait_ms {
        Some(timeout_ms) => {
            let (outcome, session) = await_turn(ctx, session_id, baseline, &over, timeout_ms).await?;
            (outcome.into(), session)
        }
        None => (SendOutcome::Sent, chat_detail(api, session_id).await?),
    };
    Ok(send_result(seq, outcome, session, &over))
}

/// The turns already over when the message is posted: every settled turn of the snapshot the send was checked on, and the summary's
/// latest turn when settled. Their ids and replies answer earlier messages, never this one, even when the baseline counts the session as
/// running only because it is "starting" or its latest turn is a pending row. Settled is decided by the state alone, as `wait.rs` and
/// `views.rs` decide it: a running turn's `completed_at` can hold a mid-turn placeholder stamp (`turn_state.rs`), and a steer into that
/// turn is this message's.
fn turns_over_before(checked: &ThreadSnapshotPayload, summary: &SessionSummary) -> HashSet<String> {
    let latest = summary.latest_turn.as_ref().and_then(Option::as_ref).map(|turn| (&turn.turn_id, turn.state));
    let turns = checked.turns.iter().map(|turn| (&turn.turn_id, turn.state)).chain(latest);
    turns.filter(|(_, state)| SETTLED_TURN_STATES.contains(state)).filter_map(|(id, _)| json::non_empty(id.as_deref()).map(str::to_owned)).collect()
}

/// What the bus says about one session while a wait on it goes on.
#[derive(Default)]
struct Heard {
    events: Cell<u64>,
    closed: Cell<bool>,
    wake: RefCell<Option<Deferred<()>>>,
}

impl Heard {
    /// Listens until the returned guard drops.
    fn listen(api: &dyn DaemonApi, session_id: &str) -> (Rc<Self>, Off) {
        let heard = Rc::new(Self::default());
        let (listener, id) = (heard.clone(), session_id.to_owned());
        let off = Off(api.subscribe(Rc::new(move |event| {
            if event.channel != "sessions" || json::get_str(&event.payload, &["id"]) != Some(&id) {
                return Ok(());
            }
            listener.events.set(listener.events.get() + 1);
            if event.r#type == "session.closed" {
                listener.closed.set(true);
            }
            let wake = listener.wake.take();
            if let Some(wake) = wake {
                wake.resolve(());
            }
            Ok(())
        })));
        (heard, off)
    }

    fn check_open(&self, session_id: &str) -> Result<()> {
        if self.closed.get() {
            return Err(ToolError::new("SESSION_NOT_FOUND", format!("Session \"{session_id}\" was closed while waiting.")).into());
        }
        Ok(())
    }

    /// Until the next event about the session, `ms` or an abort; at once when one came after `seen` was read.
    async fn next(&self, seen: u64, ms: f64, ctx: &ScopeContext) {
        if self.events.get() != seen {
            return;
        }
        let wake = Deferred::new();
        self.wake.replace(Some(wake.clone()));
        pause(ms, &ctx.signal, wake).await;
        self.wake.replace(None);
    }
}

/// The wait, then the detail the result is built from. A needs-input the snapshot does not confirm is no outcome: the summary trails
/// the host by up to one poll, so right after respond_to_request answers it can still flag the request just settled. The wait then goes
/// on until a real outcome or the timeout, resuming on the session's next bus event (or after [`STALE_RECHECK_MS`]), never looping on
/// the stale summary. For the same lag, a verdict on a turn that was already `over` when the message was posted is the list catching up,
/// not this message's outcome: the wait rebases on it and goes on. A session in error is a real failure whatever its latest turn.
async fn await_turn(
    ctx: &ScopeContext,
    session_id: &str,
    mut baseline: TurnBaseline,
    over: &HashSet<String>,
    timeout_ms: f64,
) -> Result<(TurnOutcome, SessionDetail)> {
    let remaining = remaining_from(timeout_ms, &ctx.now);
    let (heard, _off) = Heard::listen(&*ctx.api, session_id);
    loop {
        heard.check_open(session_id)?;
        let seen = heard.events.get();
        let opts = WaitForTurnOptions { timeout_ms: remaining().max(0.0), signal: ctx.signal.clone(), now: ctx.now.clone() };
        let waited = wait_for_turn(&*ctx.api, session_id, &baseline, opts).await?;
        let outcome = waited.outcome;
        if !matches!(outcome, TurnOutcome::NeedsInput | TurnOutcome::Timeout)
            && let Some(summary) = &waited.summary
            && summary.chat_session_status != Some(ThreadSessionStatus::Error)
            && let Some(latest) = summary.latest_turn.as_ref().and_then(Option::as_ref).and_then(|turn| turn.turn_id.as_ref())
            && over.contains(latest)
        {
            baseline = turn_baseline(summary);
            continue;
        }
        let session = chat_detail(&*ctx.api, session_id).await?;
        if outcome != TurnOutcome::NeedsInput || !session.pending.approvals.is_empty() || !session.pending.questions.is_empty() {
            return Ok((outcome, session));
        }
        let left = remaining();
        if left <= 0.0 || ctx.signal.aborted() {
            return Ok((TurnOutcome::Timeout, session));
        }
        // Nothing about the session moved since that verdict: wait until something does.
        heard.next(seen, left.min(STALE_RECHECK_MS), ctx).await;
    }
}

/// A send's result with its session detail fitted beside it (the reply cut first, then the plan): the external `send_message` and
/// `create_session` answer it whole (`reply: "none"`, and `"wait"` through [`dispatch_next_turn`]); an old host's `thread_send {wait}`
/// alias ([`send_from_chat`]'s legacy path) answers the same reply without the detail.
fn send_result(seq: i64, outcome: SendOutcome, session: SessionDetail, over: &HashSet<String>) -> SendResult {
    // The message's turn: one not over when it was posted: a new turn, or the running turn it steered.
    let ours = |turn_id: Option<&str>| json::non_empty(turn_id).filter(|id| !over.contains(*id)).map(str::to_owned);
    let settled = !matches!(outcome, SendOutcome::Sent | SendOutcome::NeedsInput | SendOutcome::Timeout);
    let replied = session.last_reply.as_ref().filter(|_| settled).and_then(|reply| ours(Some(&reply.turn_id)));
    let replying = replied.is_some();
    let mut head = SendHead::new(seq, outcome, &session);
    head.turn_id = replied.or_else(|| ours(session.chat.active_turn_id.as_deref()));
    // The detail was fitted on its own; beside `pending`, returned twice, it can pass the cap. Fit it again in what the rest leaves,
    // with the reply still in it as `last_reply`, so a reply too long for the result is cut there, by bytes (`fit_detail`).
    let mut session = fit_detail(session, head.detail_budget());
    // `reply` IS the detail's last_reply: returned once, which keeps a long reply inside the result cap. It is the smaller spelling of
    // it (no turnId, completedAt or key of its own), so the result still fits.
    if replying && let Some(reply) = session.last_reply.take() {
        head.reply = Some(reply.text);
        head.reply_truncated = reply.truncated;
    }
    SendResult { head, session }
}

/// A `/goal` the host runs itself: posted as the composer posts it, as a turn, and the host records the message,
/// starts NO turn and answers in a row, so there is no turn to wait for, and a turn wait would sit out its whole timeout and then call
/// the command a turn still running. With `wait_ms`, the call waits for that answer instead ([`await_goal_answer`]): outcome `failed`
/// when the command failed, `goal` otherwise, with `answer` whenever a row came and `hint` when none did. No `turn_id` and no `reply`:
/// the host records the message inside a running turn, but no agent read it.
async fn dispatch_goal_command(
    ctx: &ScopeContext,
    session_id: &str,
    checked: &ThreadSnapshotPayload,
    input: &str,
    interaction_mode: InteractionMode,
    wait_ms: Option<f64>,
) -> Result<SendResult> {
    let api = &*ctx.api;
    // Every row the send was checked on: the answer is written after them.
    let seen: HashSet<String> = checked.items.iter().map(|item| item.id().to_owned()).collect();
    let unchanged = goal_command_changes_nothing(input, checked.goal.as_ref().and_then(Option::as_ref));
    let window_ms = if unchanged { GOAL_ANSWER_SETTLE_MS } else { GOAL_ANSWER_WAIT_MS };
    let body = TurnBody::new(input, interaction_mode).command();
    let seq = send_command(api, session_id, AgentChatCommandName::Turn, body, SendCommandOptions::default()).await?.seq;
    let answer = match wait_ms {
        Some(timeout_ms) => await_goal_answer(ctx, session_id, input, &seen, timeout_ms, window_ms).await?,
        None => None,
    };
    let session = chat_detail(api, session_id).await?;
    let outcome = match &answer {
        _ if wait_ms.is_none() => SendOutcome::Sent,
        Some(answer) if answer.failed => SendOutcome::Failed,
        _ => SendOutcome::Goal,
    };
    let mut head = SendHead::new(seq, outcome, &session);
    if let Some(answer) = &answer {
        // Cut by bytes, never beside a detail that already fills the cap: `fit_detail` cannot shrink an answer.
        let text = fit_json_bytes(&answer.text, GOAL_ANSWER_BYTES);
        head.answer = Some(text.text.to_owned());
        head.answer_truncated = text.truncated;
    } else if wait_ms.is_some() {
        head.hint = Some(GOAL_NO_ANSWER_HINT);
    }
    let session = fit_detail(session, head.detail_budget()); // as `send_result` fits it
    Ok(SendResult { head, session })
}

/// Whether the goal the send was checked on makes this command one the host answers with no row: a pause of a paused goal,
/// a resume of an active one; the argument read whole, in any case, as the host's parser reads it. Its answer window is then a settle's
/// worth, in case the goal moved meanwhile, rather than [`GOAL_ANSWER_WAIT_MS`].
fn goal_command_changes_nothing(input: &str, goal: Option<&ThreadGoal>) -> bool {
    let argument = str16::slice_from(str16::trim(input), "/goal".len() as i64);
    let argument = str16::trim(&argument).to_lowercase();
    let status = goal.map(|goal| goal.status);
    (argument == "pause" && status == Some(AgentGoalStatus::Paused)) || (argument == "resume" && status == Some(AgentGoalStatus::Active))
}

/// A row answering a host `/goal`, and whether it settles the command.
struct GoalAnswerRow {
    text: String,
    failed: bool,
    settles: bool,
}

/// The rows a host `/goal` wrote, in log order: those after its own message (the last user message not in `seen` with the command's
/// text) or, when the window no longer shows it, every row not in `seen`. Three kinds answer: the status it asked for
/// (`goal.status`) and why it failed (`goal.command.failed`), which the host appends LAST, once the provider has answered, so either
/// settles the command; and the goal's new state (a `goal.updated` row the GUI shows, never a hidden `progress` tick), which can still
/// have siblings on their way.
fn goal_answer_rows(items: &[ThreadItem], input: &str, seen: &HashSet<String>) -> Vec<GoalAnswerRow> {
    let own_message = |item: &ThreadItem| matches!(item, ThreadItem::Message(m) if m.role == ThreadMessageRole::User && !seen.contains(&m.id) && m.text == input);
    let from = items.iter().rposition(own_message).map_or(0, |at| at + 1);
    let mut rows = Vec::new();
    for item in &items[from..] {
        let ThreadItem::Activity(item) = item else { continue };
        if seen.contains(&item.id) {
            continue;
        }
        let summary = &item.summary;
        match item.activity_kind.as_str() {
            GOAL_COMMAND_FAILED_ACTIVITY_KIND => {
                let text = match json::non_empty(json::get_str(&item.payload, &["detail"])) {
                    Some(detail) => format!("{summary}: {detail}"),
                    None => summary.clone(),
                };
                rows.push(GoalAnswerRow { text, failed: true, settles: true });
            }
            // A deploy's hold writes one of these too (`heldForUpdate`): it answers nobody's `/goal`.
            GOAL_STATUS_ACTIVITY_KIND if json::get_bool(&item.payload, &["heldForUpdate"]) != Some(true) => {
                rows.push(GoalAnswerRow { text: summary.clone(), failed: false, settles: true });
            }
            // A row whose payload does not parse is still shown, by the GUI and by read_transcript.
            GOAL_ACTIVITY_KIND if !parse_goal_updated_payload(&item.payload).is_some_and(|update| is_hidden_goal_change(update.change)) => {
                rows.push(GoalAnswerRow { text: summary.clone(), failed: false, settles: false });
            }
            _ => {}
        }
    }
    rows
}

/// What a host `/goal` was answered.
struct GoalAnswer {
    text: String,
    failed: bool,
}

/// Wait for a host `/goal`'s answer ([`goal_answer_rows`]): done at a status or a failure row, or [`GOAL_ANSWER_SETTLE_MS`] after the
/// first goal update, so the rest of the same command is read with it. The window (`window_ms`) runs while the session is up (the host
/// starts one first when there is none, and a restart starts the window again) and the call's `timeout_ms` bounds everything. The thread
/// is read again on each bus event about the session, else every [`GOAL_ANSWER_RECHECK_MS`]: a status answer moves no field of the
/// summary. `None` when no row came.
async fn await_goal_answer(
    ctx: &ScopeContext,
    session_id: &str,
    input: &str,
    seen: &HashSet<String>,
    timeout_ms: f64,
    window_ms: f64,
) -> Result<Option<GoalAnswer>> {
    // Elapsed time as wait.rs counts it, for every bound alike: the larger of the caller's clock and the monotonic one.
    let mark = || (ctx.now(), monotonic_ms());
    let since = |(clock, mono): (i64, f64)| ((ctx.now() - clock) as f64).max(monotonic_ms() - mono);
    let started = mark();
    let answer_of = |rows: &[GoalAnswerRow]| {
        (!rows.is_empty()).then(|| GoalAnswer {
            text: rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join("\n"),
            failed: rows.iter().any(|r| r.failed),
        })
    };
    let (heard, _off) = Heard::listen(&*ctx.api, session_id);
    // Since when the session has been up, and since when the first goal update has been in.
    let mut up = None;
    let mut settling = None;
    loop {
        heard.check_open(session_id)?;
        let events = heard.events.get();
        let snap = read_thread(&*ctx.api, session_id).await?;
        let rows = goal_answer_rows(&snap.items, input, seen);
        if rows.iter().any(|r| r.settles) {
            return Ok(answer_of(&rows));
        }
        up = if matches!(snap.head.session.status, ThreadSessionStatus::Ready | ThreadSessionStatus::Running) { up.or_else(|| Some(mark())) } else { None };
        if !rows.is_empty() && settling.is_none() {
            settling = Some(mark());
        }
        let left = (timeout_ms - since(started))
            .min(up.map_or(f64::INFINITY, |up| window_ms - since(up)))
            .min(settling.map_or(f64::INFINITY, |settling| GOAL_ANSWER_SETTLE_MS - since(settling)));
        if left <= 0.0 || ctx.signal.aborted() {
            return Ok(answer_of(&rows));
        }
        // Nothing about the session moved during that read: wait until something does, or look again shortly.
        heard.next(events, left.min(GOAL_ANSWER_RECHECK_MS), ctx).await;
    }
}

fn invalid(message: impl Into<String>) -> rt::Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

/// The plan the GUI's Implement button sends: the LATEST proposed plan, unless a later user message already implemented it. That is the
/// host's own `has_actionable_proposed_plan` rule, judged on the snapshot just read ([`proposed_plan`], the one rule get_session and
/// read_transcript use too) rather than on the summary flag, which trails the host by up to one poll: a second call in that window would
/// send the plan twice. A plan over the 16 KiB wire cap arrives slimmed (`payload.truncated`) and is read back whole: the agent must
/// never implement a cut plan.
async fn actionable_plan_markdown(api: &dyn DaemonApi, session_id: &str, snap: &ThreadSnapshotPayload) -> Result<String> {
    let Some(latest) = proposed_plan(&snap.items) else {
        return Err(invalid("This session has no proposed plan to implement (get_session.plan); ask for one with send_message {planMode:true}."));
    };
    if !latest.actionable {
        return Err(invalid("The latest proposed plan was already sent for implementation; follow up with send_message."));
    }
    let plan = latest.item;
    let mut whole = Value::Null;
    let mut payload = &plan.payload;
    if json::get_bool(payload, &["truncated"]) == Some(true) {
        whole = expect_ok(api.request(DaemonMethod::Get, &agent_chat_routes::item(session_id, &plan.id), DaemonRequestOptions::default()).await?)?;
        let activity = json::get_str(&whole, &["item", "kind"]) == Some("activity");
        payload = json::get(&whole, &["item", "payload"]).filter(|_| activity).unwrap_or(&Value::Null);
    }
    let markdown = json::get_str(payload, &["planMarkdown"]).unwrap_or_default();
    if str16::trim(markdown).is_empty() {
        return Err(invalid("The latest proposed plan has no text to implement."));
    }
    Ok(markdown.to_owned())
}

// --- The catalog tools ---

const MAX_REPLY_WAIT_SECONDS: i64 = 600;
const DEFAULT_REPLY_WAIT_SECONDS: i64 = 120;
/// The most unfinished children a chat's tools may have made (every relation, agent-created only).
pub const MAX_OPEN_CHILDREN: usize = 6;
/// Agent depth: agent-created delegate and opened links, a top-level chat's child being 1.
pub const MAX_AGENT_DEPTH: i64 = 2;
/// How long a child with no turn on its summary yet counts as unfinished (its first turn shows within a host poll).
const NEW_CHILD_GRACE_MS: f64 = 60_000.0;
/// A chat caller's text, room left for the provenance header. UTF-16 units.
const CHAT_TEXT_MAX_CHARS: usize = MAX_TURN_INPUT_CHARS - THREAD_MESSAGE_OVERHEAD_CHARS;
/// A reply's ceiling in a result, in UTF-8 bytes of its JSON.
const REPLY_RESULT_MAX_BYTES: i64 = 40_000;

/// The provenance-headed text of a turn a chat causes, through the executor's one header builder. With `reply: "none"` the header
/// tells the receiver how to answer, truthfully: a receiver narrower than the sender may not message it (never broader), so it is
/// told its answer stays visible in its own chat instead (`sender_reachable`).
fn provenance_for(
    ctx: &CallContext,
    caller: &ThreadCaller,
    origin: ThreadMessageOrigin,
    text: &str,
    reply: ThreadReplyMode,
    receiver_mode: RuntimeMode,
) -> String {
    let sender_reachable = Some(runtime_modes_up_to(receiver_mode).contains(&caller.runtime_mode));
    ctx.turn.provenance(origin, text, reply, ProvenanceOptions { sender_reachable })
}

/// Refused for an external caller: the chat-only reply mode ("External client calls a chat-only field").
fn external_reply(reply: Option<ThreadReplyMode>) -> Result<()> {
    if reply == Some(ThreadReplyMode::Notify) {
        return Err(invalid("reply \"notify\" delivers the answer as a message to the calling chat: it is for in-chat agents. Use \"wait\" or \"none\"."));
    }
    Ok(())
}

/// The subscription's idempotency key: one per tool call (the provider's call id), so a host that re-sends the same call after a restart
/// answers the same subscription, never a second message.
fn subscription_key(caller: &ThreadCaller, tool: &str, target: &str) -> String {
    crypto::sha256_hex(format!("{}\0{}\0{tool}\0{target}", caller.thread_id, caller.call_id))
}

/// The chat a message goes to.
struct Target {
    id: String,
    title: String,
}

/// What a reply wait answered, as a result: the reply (another chat's words), a notice, or that it will come as a message.
fn reply_result(wait: &ReplyWaitResponse, target: &Target) -> Map<String, Value> {
    let mut result = Map::new();
    match wait {
        ReplyWaitResponse::Replied { turn_id, state, reply, error, .. } => {
            let empty = *state == ReplyWaitTurnState::Completed && reply.is_none();
            if !empty {
                set(&mut result, "notice", UNTRUSTED_NOTICE);
            }
            set(&mut result, "outcome", state);
            if let Some(turn_id) = turn_id {
                set(&mut result, "turnId", turn_id);
            }
            if empty {
                set(&mut result, "emptyReply", true);
                set(&mut result, "hint", reply_notice_text(ReplyNoticeKind::Empty, &target.title, &target.id, None));
                return result;
            }
            if let Some(reply) = reply {
                let reply = fit_json_bytes(reply, REPLY_RESULT_MAX_BYTES);
                set(&mut result, "reply", reply.text);
                if reply.truncated {
                    set(&mut result, "replyTruncated", true);
                }
            }
            if let Some(error) = error {
                set(&mut result, "error", error);
            }
        }
        ReplyWaitResponse::Notify { reason, .. } => {
            let (outcome, hint) = match reason {
                ReplyWaitNotifyReason::NeedsInput => (
                    "needs-input",
                    "That chat's turn is waiting for its user; its final reply will be delivered to you as a new message. End your turn or go on with other work.",
                ),
                ReplyWaitNotifyReason::Timeout => {
                    ("timeout", "No reply yet; it will be delivered to you as a new message. End your turn or go on with other work; never poll.")
                }
            };
            set(&mut result, "outcome", outcome);
            set(&mut result, "willNotify", true);
            set(&mut result, "hint", hint);
        }
        ReplyWaitResponse::Closed => {
            set(&mut result, "outcome", "closed");
            set(&mut result, "hint", format!("\"{}\" was closed before replying.", clip_text(&target.title, MAX_ECHO_CHARS)));
        }
    }
    result
}

/// A wait that failed after its message went out, said truthfully (the message is never to be sent again): a wait refused for a cycle or
/// while Orquester restarts leaves the subscription without a waiter, so its reply is delivered as a message; another wait holding it
/// gets it there; a subscription that is gone delivers nothing here.
fn wait_failure(code: &str, message: &str) -> Map<String, Value> {
    let why = format!("{code}: {message}");
    let (will_notify, hint) = match code {
        WAIT_CYCLE | "HOST_UNAVAILABLE" => (
            true,
            format!(
                "The message was sent, but its reply could not be waited for here ({why}). Its final reply will be delivered to you as a new message; do not send it again."
            ),
        ),
        "COMMAND_REJECTED" => (
            false,
            format!("The message was sent, and another wait of this chat already holds its reply ({why}): the reply returns there, not here. Do not send it again."),
        ),
        "THREAD_NOT_FOUND" => (
            false,
            format!(
                "The message was sent, but its reply subscription is gone ({why}) — the chat may have closed. No reply will come here; get_session shows its state. Do not send it again."
            ),
        ),
        _ => (
            false,
            format!(
                "The message was sent, but waiting for its reply failed ({why}). Whether the reply arrives as a message is unknown; check with get_session or read_transcript before sending again."
            ),
        ),
    };
    let mut result = Map::new();
    set(&mut result, "willNotify", will_notify);
    set(&mut result, "hint", hint);
    result
}

/// [`converse`]'s message; `reply` is `Wait` or `Notify`.
struct ConverseInput {
    text: String,
    reply: ThreadReplyMode,
    origin: ThreadMessageOrigin,
    interaction_mode: InteractionMode,
    attachments: Vec<AttachmentRef>,
    timeout_seconds: i64,
    tool: &'static str,
}

/// Send a chat caller's reply-requesting message: the subscription is persisted before the message is posted or queued for
/// delivery (the socket-only route); with `Wait`, the caller's waiter attaches until the bound turn's reply, the timeout or a question
/// (then the reply comes as a message: `willNotify`). A cancelled call releases its waiter.
async fn converse(ctx: &CallContext, caller: &ThreadCaller, target: &Target, input: ConverseInput) -> Result<Map<String, Value>> {
    let Some(caused_by) = &ctx.turn.caused_by else {
        return Err(ToolError::new("INTERNAL", "The turn this message causes has no exchange.").into());
    };
    let mut body = Map::new();
    set(&mut body, "fromThreadId", &caller.thread_id);
    set(&mut body, "reply", input.reply);
    set(&mut body, "input", &input.text);
    if !input.attachments.is_empty() {
        set(&mut body, "attachments", &input.attachments);
    }
    set(&mut body, "interactionMode", input.interaction_mode);
    set(&mut body, "context", [thread_message_context(&caller.thread_id)]);
    set(&mut body, "causedBy", caused_by);
    set(&mut body, "origin", input.origin);
    set(&mut body, "idempotencyKey", subscription_key(caller, input.tool, &target.id));
    let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
    // The message is out: an answer with an odd field must not read as a failed send.
    let sub: Value = expect_ok(ctx.api.request(DaemonMethod::Post, &agent_chat_routes::reply_subscriptions(&target.id), opts).await?)?;
    let subscription_id = json::get_str(&sub, &["subscriptionId"]).unwrap_or_default();
    let mut result = Map::new();
    for key in ["delivery", "subscriptionId"] {
        if let Some(value) = sub.get(key) {
            set(&mut result, key, value);
        }
    }
    if input.reply == ThreadReplyMode::Notify {
        set(&mut result, "willNotify", true);
        let hint = if json::get_str(&sub, &["delivery"]) == Some("queued") {
            "The message is queued. Its final reply will reach you automatically."
        } else {
            "Its final reply will be delivered to you as a new message; end your turn or go on with other work."
        };
        set(&mut result, "hint", hint);
        return Ok(result);
    }
    let answered = await_reply_subscription(&ctx.api, &target.id, subscription_id, input.timeout_seconds, &ctx.signal, caller.delivered.clone()).await;
    let answer = match answered {
        Ok(answer) => reply_result(&answer, target),
        Err(error) => {
            // The message is saved and sent (or queued): only the wait failed, never a failed send the agent would repeat. What happens
            // to the reply depends on why the wait failed.
            let failure = to_safe_tool_error(&error).structured_content;
            wait_failure(&failure.code, &failure.message)
        }
    };
    spread(&mut result, answer);
    Ok(result)
}

/// The refusal of a message to a chat that waits for its user, worded for a chat caller (who answers only its own children's questions).
fn chat_pending_refusal(snap: &ThreadSnapshotPayload, session_id: &str) -> Result<()> {
    let Some((open, detail)) = open_requests(snap) else { return Ok(()) };
    let message = format!(
        "Session \"{session_id}\" is waiting for its user to answer {open}; it takes no steering message until they do. Send with reply \"wait\" or \"notify\" to queue the message until they answer, or respond_to_request for a question of a chat you created."
    );
    Err(ToolError::with_detail("PENDING_REQUEST", message, detail).into())
}

/// Whether the target's agent has a plan mode, from the capability catalogue (as get_session reports `supports.planMode`); `None` when
/// the capabilities could not be read.
async fn target_plan_mode(api: &dyn DaemonApi, ref_id: &str) -> Result<Option<bool>> {
    let view = build_view_context(api).await?;
    let caps = view.adapter_by_ref_id.get(ref_id).and_then(|adapter| view.capabilities_by_adapter.get(adapter.as_str()));
    Ok(caps.map(|caps| supports_from(Some(caps)).plan_mode))
}

/// External `reply: "wait"`: a working target gets the message as its NEXT turn, never a steer. Posted with the host's `ifIdle`
/// precondition (refused `TURN_NOT_IDLE`, unrecorded) and, while the target works or waits for its user, posted again under the SAME
/// command id once it is idle, then waited on as a turn. Still busy at the timeout: nothing was sent (`sent: false`). Inline attachments
/// (`upload`) are uploaded only once the session reads idle, right before the first post, and reused by every retry; the call stops
/// before any post once it is cancelled.
async fn dispatch_next_turn(
    ctx: &ScopeContext,
    session_id: &str,
    mut body: TurnBody,
    timeout_ms: f64,
    upload: Option<&[AttachmentInput]>,
) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let remaining = remaining_from(timeout_ms, &ctx.now);
    let command_id = crypto::random_uuid();
    let not_sent = || {
        let mut result = Map::new();
        set(&mut result, "outcome", "timeout");
        set(&mut result, "sent", false);
        set(
            &mut result,
            "hint",
            "The session stayed busy for the whole wait, so the message was not sent. Send it again, or with reply \"none\" to steer its running turn.",
        );
        result
    };
    let cancelled = || rt::Error::from(ToolError::new("CANCELLED", "The call was cancelled before the message was sent."));
    // Until the session reads idle (or failed), true, or the timeout, false; `after_next_event` once the host refused a post.
    let until_idle = async |after_next_event: bool| -> Result<bool> {
        let left = remaining();
        if left <= 0.0 {
            return Ok(false);
        }
        let opts = WaitWhileWorkingOptions {
            until: Some(Rc::new(|state| matches!(state, WorkState::Idle | WorkState::Failed))),
            after_next_event,
            ..WaitWhileWorkingOptions::new(left, ctx.signal.clone(), ctx.now.clone())
        };
        let waited = wait_while_working(api, &[session_id.to_owned()], opts).await?;
        if matches!(waited.reports.get(session_id), Some(None)) {
            return Err(ToolError::new("SESSION_NOT_FOUND", format!("Session \"{session_id}\" was closed while the message waited for it.")).into());
        }
        if waited.cancelled || ctx.signal.aborted() {
            return Err(cancelled());
        }
        Ok(!waited.timed_out)
    };
    if let Some(files) = upload {
        // Nothing is uploaded for a message that may never be sent: first the session must read idle.
        if !until_idle(false).await? {
            return Ok(not_sent());
        }
        body.attachments = upload_inline_attachments(api, session_id, files, UploadInlineAttachmentsOptions::default()).await?;
    }
    let mut command = body.command();
    set(&mut command, "ifIdle", true);
    loop {
        if ctx.signal.aborted() {
            return Err(cancelled());
        }
        let summary = require_chat_session(api, session_id).await?;
        let checked = read_thread(api, session_id).await?;
        let baseline = turn_baseline(&summary);
        let over = turns_over_before(&checked, &summary);
        if ctx.signal.aborted() {
            return Err(cancelled());
        }
        let sent = async {
            let opts = SendCommandOptions { command_id: Some(command_id.clone()), ..Default::default() };
            let seq = send_command(api, session_id, AgentChatCommandName::Turn, &command, opts).await?.seq;
            let (outcome, session) = await_turn(ctx, session_id, baseline, &over, remaining().max(0.0)).await?;
            Ok::<_, rt::Error>(object_of(&send_result(seq, outcome.into(), session, &over)))
        };
        match sent.await {
            Err(error) if error.downcast_ref::<ToolError>().is_some_and(|error| error.code == TURN_NOT_IDLE.as_str()) => {}
            sent => return sent,
        }
        // The host said busy: look again only once something about the session moved, so a busy reason these reads cannot see (a compaction
        // in flight) never turns into a re-post loop. The uploaded attachments ride every retry (a message the host never took leaves them
        // to its unreferenced-attachment sweep only in that last race).
        if !until_idle(true).await? {
            return Ok(not_sent());
        }
    }
}

/// Attachments as a card lists them: a path, or a name and size, never the bytes.
fn attachment_rows(attachments: &[AttachmentInput]) -> impl Iterator<Item = ApprovalPreviewFieldRow> {
    attachments.iter().enumerate().map(|(index, file)| {
        let value = match file {
            AttachmentInput::Path { path } => path.clone(),
            AttachmentInput::Inline { name, base64, .. } => format!("{name} ({} bytes)", str16::len(base64) * 3 / 4),
        };
        row(&format!("Attachment {}", index + 1), value)
    })
}

/// Filesystem paths among the attachments, as the gate classifies them (each must lie inside a project) and the upload reads them.
fn attachment_paths(api: &dyn DaemonApi, caller: &ThreadCaller, attachments: &[AttachmentInput]) -> Result<Vec<String>> {
    let root = api.fs_root();
    let paths = attachments.iter().filter_map(|file| match file {
        AttachmentInput::Path { path } => Some(path),
        AttachmentInput::Inline { .. } => None,
    });
    paths.map(|path| Ok(resolve(&[&root, &caller_host_path(Some(caller), path, &root)?]))).collect()
}

zod::schema! {
    static REPLY_FIELD = z::enum_(["wait", "notify", "none"]);
    static TIMEOUT_SECONDS_FIELD = z::number()
        .int()
        .min(1)
        .max(MAX_REPLY_WAIT_SECONDS)
        .optional()
        .describe(format!("For \"wait\" (default {DEFAULT_REPLY_WAIT_SECONDS})."));
}

/// Seconds, as a timeout in ms.
fn seconds_to_ms(seconds: i64) -> f64 {
    (seconds * 1000) as f64
}

// --- send_message ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendArgs {
    session_id: String,
    text: Option<String>,
    #[serde(default)]
    attachments: Vec<AttachmentInput>,
    #[serde(default)]
    plan_mode: bool,
    #[serde(default)]
    implement_plan: bool,
    reply: Option<ThreadReplyMode>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    timeout_seconds: Option<i64>,
}

async fn scope_send_message(args: SendArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let Some(caller) = ctx.caller.thread() else {
        external_reply(args.reply)?;
        return Ok(ScopeClaim { sessions: vec![args.session_id], ..Default::default() });
    };
    if args.implement_plan && caller.planning {
        let message = "You are planning: implementing a plan starts editing work. Propose it in your plan instead.";
        return Err(ToolError::new("PERMISSION_DENIED", message).into());
    }
    // A turn-causing Act (plan carries on); its reply is read with the Act's own rights.
    let claim = ScopeClaim { causes_turn_in: vec![args.session_id.clone()], self_: Some(ScopeSelf::Refuse), ..Default::default() };
    let claim = session_claim(&ctx, &args.session_id, claim).await?;
    let paths = attachment_paths(&*ctx.api, caller, &args.attachments)?;
    Ok(ScopeClaim { paths: (!paths.is_empty()).then_some(paths), ..claim })
}

async fn approve_send_message(args: SendArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let action = if args.implement_plan { "send its plan for implementation to" } else { "send a message to" };
    let mut rows = vec![row("Reply", args.reply.unwrap_or(ThreadReplyMode::Wait).as_str())];
    if args.plan_mode {
        rows.push(row("Mode", "plan"));
    }
    rows.extend(attachment_rows(&args.attachments));
    let text = args.text.filter(|_| !args.implement_plan);
    session_card(&ctx, &args.session_id, action, rows, SessionCardMore { text, ..Default::default() }).await
}

async fn run_send_message(args: SendArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let caller = ctx.caller.thread();
    let reply = args.reply.unwrap_or(ThreadReplyMode::Wait);
    let timeout_seconds = args.timeout_seconds.unwrap_or(DEFAULT_REPLY_WAIT_SECONDS);
    let summary = require_chat_session(&*ctx.api, &args.session_id).await?;
    let text = str16::trim(args.text.as_deref().unwrap_or_default());
    if args.implement_plan {
        if !text.is_empty() || !args.attachments.is_empty() {
            return Err(invalid("implementPlan sends the session's own plan: give no text or attachments."));
        }
        if args.plan_mode {
            return Err(invalid("implementPlan sends in default mode: leave planMode out."));
        }
    } else if text.is_empty() && args.attachments.is_empty() {
        return Err(invalid("A message needs text or at least one attachment."));
    }
    let limit = if caller.is_none() { MAX_TURN_INPUT_CHARS } else { CHAT_TEXT_MAX_CHARS };
    let length = str16::len(text);
    if length > limit {
        return Err(invalid(format!("The message is {length} characters; the limit is {limit}.")));
    }
    match caller {
        None => send_external(&args, &ctx, &summary, text, reply, timeout_seconds).await,
        Some(caller) => send_from_chat(&args, &ctx, caller, &summary, text, reply, timeout_seconds).await,
    }
}

async fn send_external(
    args: &SendArgs,
    ctx: &CallContext,
    summary: &SessionSummary,
    text: &str,
    reply: ThreadReplyMode,
    timeout_seconds: i64,
) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let timeout_ms = seconds_to_ms(timeout_seconds);
    let (id, ref_id) = (summary.id.as_str(), summary.ref_id.as_str());
    // Where the HOST runs goals (Codex), `/goal …` is a goal command and never a prompt.
    let goal_text = !args.implement_plan && is_goal_command_text(text);
    let view = if goal_text || args.plan_mode { Some(build_view_context(api).await?) } else { None };
    let adapter = view.as_ref().and_then(|view| view.adapter_by_ref_id.get(ref_id).copied());
    let caps = view.as_ref().and_then(|view| view.capabilities_by_adapter.get(adapter?.as_str()));
    if goal_text && caps.is_none() {
        return Err(invalid(format!("A /goal can't be routed for {ref_id} right now: its capabilities could not be read. Retry shortly.")));
    }
    let goals = || parse_goal_support(caps?.get("goals")?);
    let host_goal = goal_text && goals().is_some_and(|goals| goals.command == AdapterGoalCommand::Host);
    if host_goal && !args.attachments.is_empty() {
        return Err(invalid("A goal can't include attachments."));
    }
    // A steer is held back by an open request; a message for the next turn waits behind it.
    let checked = if reply == ThreadReplyMode::None || host_goal { ready_to_send(api, summary, host_goal).await? } else { read_thread(api, id).await? };
    if args.plan_mode && !supports_from(caps).plan_mode {
        return Err(invalid(if caps.is_some() {
            let toggle = if adapter == Some(AgentAdapterId::Opencode) { " — use update_session {options:{agent:\"plan\"}}" } else { "" };
            format!("{ref_id} has no plan mode toggle{toggle}.")
        } else {
            format!("Plan mode can't be confirmed for {ref_id} right now: its capabilities could not be read. Retry shortly, or send without planMode.")
        }));
    }
    let interaction_mode = if args.plan_mode { InteractionMode::Plan } else { InteractionMode::Default };
    if host_goal {
        let wait_ms = (reply == ThreadReplyMode::Wait).then_some(timeout_ms);
        return Ok(object_of(&dispatch_goal_command(ctx, id, &checked, text, interaction_mode, wait_ms).await?));
    }
    let input =
        if args.implement_plan { build_plan_implementation_prompt(&actionable_plan_markdown(api, id, &checked).await?) } else { text.to_owned() };
    let mut body = TurnBody::new(input, interaction_mode);
    let files = Some(&args.attachments[..]).filter(|files| !files.is_empty());
    if reply == ThreadReplyMode::None {
        if let Some(files) = files {
            body.attachments = upload_inline_attachments(api, id, files, UploadInlineAttachmentsOptions::default()).await?;
        }
        return Ok(object_of(&dispatch_turn(ctx, id, &checked, &body, None).await?));
    }
    dispatch_next_turn(ctx, id, body, timeout_ms, files).await
}

async fn send_from_chat(
    args: &SendArgs,
    ctx: &CallContext,
    caller: &ThreadCaller,
    summary: &SessionSummary,
    text: &str,
    reply: ThreadReplyMode,
    timeout_seconds: i64,
) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let sessions = list_sessions(api, None).await?;
    let reference = chat_thread_ref(&ctx.caller, &sessions, summary, None);
    let target = Target { id: summary.id.clone(), title: summary.title.clone() };
    let ref_id = &summary.ref_id;
    // Plan carries on: a planning caller's message plans too; an agent with no plan mode is refused.
    let planning = ctx.turn.interaction_mode == InteractionMode::Plan;
    let interaction_mode = if planning || args.plan_mode { InteractionMode::Plan } else { InteractionMode::Default };
    let planned = interaction_mode == InteractionMode::Plan;
    if planned {
        let supported = target_plan_mode(api, ref_id).await?;
        if supported != Some(true) {
            if planning {
                let message = format!("You are planning and {ref_id} has no plan mode, so it cannot be given work from here. Propose it in your plan instead.");
                return Err(ToolError::new("PERMISSION_DENIED", message).into());
            }
            return Err(invalid(if supported == Some(false) {
                format!("{ref_id} has no plan mode toggle.")
            } else {
                format!("Plan mode can't be confirmed for {ref_id} right now. Retry shortly, or send without planMode.")
            }));
        }
    }
    let checked = read_thread(api, &summary.id).await?;
    // The plan is the target's own words, sent as the GUI's Implement sends it (the host marks the plan implemented by that prefix); the
    // context chip, not a header, says another chat sent it.
    let input = if args.implement_plan {
        build_plan_implementation_prompt(&actionable_plan_markdown(api, &summary.id, &checked).await?)
    } else {
        provenance_for(ctx, caller, ThreadMessageOrigin::Sent, text, reply, checked.head.runtime_mode)
    };
    let attachments = if args.attachments.is_empty() {
        vec![]
    } else {
        let opts = UploadInlineAttachmentsOptions { caller: Some(caller), ..Default::default() };
        upload_inline_attachments(api, &summary.id, &args.attachments, opts).await?
    };
    // The alias sets `legacy_alias: "thread_send"` exactly for `thread_send {wait: true}` (`legacy_aliases.rs`).
    let legacy_wait = ctx.legacy_alias.as_deref() == Some("thread_send") && reply == ThreadReplyMode::Wait;
    let mut result = Map::new();
    if reply == ThreadReplyMode::None || legacy_wait {
        chat_pending_refusal(&checked, &summary.id)?;
        let context = vec![thread_message_context(&caller.thread_id)];
        let body = TurnBody { input, attachments, interaction_mode, context, caused_by: ctx.turn.caused_by.clone() };
        if reply == ThreadReplyMode::None {
            let sent = dispatch_turn(ctx, &summary.id, &checked, &body, None).await?.head;
            set(&mut result, "sessionId", &summary.id);
            set(&mut result, "outcome", sent.outcome);
            set(&mut result, "seq", sent.seq);
            if planned {
                set(&mut result, "planMode", true);
            }
            spread(&mut result, reference);
            return Ok(result);
        }
        // The legacy `thread_send {wait}` alias: the old semantics: a working target is steered and that turn waited on; a timeout
        // just returns (nothing is delivered later).
        let wait_ms = Some(seconds_to_ms(timeout_seconds));
        let mut sent = as_waiter(&caller.thread_id, &summary.id, || dispatch_turn(ctx, &summary.id, &checked, &body, wait_ms)).await?.head;
        let words = sent.reply.take();
        let truncated = std::mem::take(&mut sent.reply_truncated);
        if words.is_some() {
            set(&mut result, "notice", UNTRUSTED_NOTICE);
        }
        set(&mut result, "sessionId", &summary.id);
        spread(&mut result, object_of(&sent));
        if let Some(words) = words {
            set(&mut result, "reply", words);
            if truncated {
                set(&mut result, "replyTruncated", true);
            }
        }
        spread(&mut result, reference);
        return Ok(result);
    }
    let input = ConverseInput { text: input, reply, origin: ThreadMessageOrigin::Sent, interaction_mode, attachments, timeout_seconds, tool: "send_message" };
    let mut answered = converse(ctx, caller, &target, input).await?;
    if let Some(notice) = json::delete(&mut answered, "notice") {
        set(&mut result, "notice", notice);
    }
    set(&mut result, "sessionId", &summary.id);
    spread(&mut result, answered);
    if planned {
        set(&mut result, "planMode", true);
    }
    spread(&mut result, reference);
    Ok(result)
}

fn build_send_message() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "send_message".to_owned(),
        title: "Send a message".to_owned(),
        description: "Message a chat. reply \"wait\" (default) returns the final reply, or returns early on a user request or timeoutSeconds. \"none\" returns at once and steers a running turn (PENDING_REQUEST while awaiting the user).".to_owned(),
        input: z::shape([
            ("sessionId", z::string().min(1).describe("From list_sessions.")),
            ("text", z::string().optional()),
            (
                "attachments",
                z::array(ATTACHMENT_INPUT_SCHEMA.clone()).max(MAX_ATTACHMENTS as i64).optional().describe("{path} inside a project, or {name, base64}."),
            ),
            ("planMode", z::boolean().optional().describe("Send in plan mode.")),
            ("implementPlan", z::boolean().optional().describe("Send its latest proposed plan to implement.")),
            ("reply", REPLY_FIELD.optional()),
            ("timeoutSeconds", TIMEOUT_SECONDS_FIELD.clone()),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        annotations: MUTATING,
    };
    define_tool(
        OrquesterTool::new(spec, scope_send_message, run_send_message)
            .with_chat_note("All modes steer a running turn. \"notify\" returns at once. Both \"wait\" and \"notify\" use the final answer of the turn that takes your message, which may cover other work too. A wait cut short continues as notify (willNotify). Never message yourself.")
            .with_external_note("With \"wait\" a busy chat takes your message as its next turn. On Codex the host runs `/goal …` itself and outcome \"goal\" carries its answer.")
            .with_approval(approve_send_message),
    )
}

// --- create_session ---

rt::string_enum! {
    /// Where a launch's account came from.
    pub enum AccountSource { Requested = "requested", Inherited = "inherited", FamilyDefault = "family-default" }
}

/// The conversation a resume names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeRow {
    pub id: String,
    /// The agent's registry ref id.
    pub agent: String,
    pub title: String,
    pub home: AgentConversationHome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// What [`launch_model`] picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchModel {
    pub slug: String,
    pub is_legacy: bool,
}

/// What [`launch_account`] picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchAccount {
    /// Absent: the launch names none (the family default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub source: AccountSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A delegated task's default tab title: "Task: " and the prompt's first line, cut short.
fn delegate_title(prompt: &str) -> String {
    let line = str16::trim(str16::trim(prompt).split('\n').next().unwrap_or_default());
    if line.is_empty() {
        return "Task".to_owned();
    }
    if str16::len(line) > 60 { format!("Task: {}…", str16::slice(line, 0, 59)) } else { format!("Task: {line}") }
}

/// A child that has not finished: working, waiting for its user, or opened a moment ago with no turn yet.
fn unfinished(s: &SessionSummary, now: i64) -> bool {
    if s.has_pending_approvals == Some(true) || s.has_pending_user_input == Some(true) || s.chat_pending == Some(true) {
        return true;
    }
    let latest = s.latest_turn.as_ref().and_then(Option::as_ref);
    if matches!(s.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting))
        || latest.is_some_and(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending))
        || s.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing)
    {
        return true;
    }
    latest.is_none() && now as f64 - date::parse(&s.created_at) < NEW_CHILD_GRACE_MS
}

/// The agent depth of a tab: its lineage's recorded `delegation_depth`, else the counting links walked up the open tabs.
fn agent_depth(sessions: &[SessionSummary], thread_id: &str) -> i64 {
    let by_id: HashMap<&str, &SessionSummary> = sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut depth = 0;
    let mut seen = HashSet::new();
    let mut current = by_id.get(thread_id);
    while let Some(tab) = current
        && let Some(lineage) = &tab.lineage
        && seen.insert(tab.id.as_str())
    {
        if let Some(recorded) = lineage.delegation_depth {
            return depth + recorded;
        }
        if lineage.relation == ThreadLineageRelation::Delegate || (lineage.relation == ThreadLineageRelation::Opened && lineage.agent_created) {
            depth += 1;
        }
        current = by_id.get(lineage.parent_thread_id.as_str());
    }
    depth
}

/// The model a launch gets (`resolve_launch_model`, the one function `list_agents` reports its default with): the named one
/// (legacy accepted and marked), else the inherited one while the catalogue still lists it, else the catalogue default (never a legacy
/// model). Fails on an unknown `requested` model, and while the catalogue is still loading. `agent` comes from `load_agents` with
/// `include_legacy_models`.
pub fn launch_model(agent: &AgentView, requested: Option<&str>, inherited: Option<&str>) -> Result<LaunchModel> {
    let named = match requested {
        Some(requested) => Some(find_model(agent, requested)?),
        None => json::non_empty(inherited).and_then(|inherited| agent.models.iter().find(|model| model.slug == inherited)),
    };
    if let Some(model) = named {
        return Ok(LaunchModel { slug: model.slug.clone(), is_legacy: model.is_legacy == Some(true) });
    }
    let catalogue: Vec<ProviderModel> = agent
        .models
        .iter()
        .map(|model| ProviderModel {
            slug: model.slug.clone(),
            name: model.name.clone(),
            is_default: Some(model.is_default),
            is_legacy: model.is_legacy.filter(|legacy| *legacy),
            ..Default::default()
        })
        .collect();
    let Some(pick) = resolve_launch_model(&catalogue, None) else {
        return Err(invalid(format!("Still loading {}'s models — retry in a moment (list_agents).", agent.id)));
    };
    Ok(LaunchModel { slug: pick.slug.clone(), is_legacy: pick.is_legacy == Some(true) })
}

/// The account a launch names and where it came from: requested, this chat's (same agent), or the family default. A transcript in
/// a managed account's home is visible only from there, so `resume` forces that account (the GUI's `resumeAccountId`). Fails only on a
/// `requested` account the agent does not have.
pub fn launch_account(agent: &AgentView, requested: Option<&str>, inherited: Option<&str>, resume: Option<&ResumeRow>) -> Result<LaunchAccount> {
    let forced = resume.filter(|resume| resume.home == AgentConversationHome::Account).and_then(|resume| json::non_empty(resume.account_id.as_deref()));
    if let Some(forced) = forced {
        validate_account_id(agent, requested)?;
        let asked = requested == Some(forced);
        return Ok(LaunchAccount {
            account_id: Some(forced.to_owned()),
            source: if asked { AccountSource::Requested } else { AccountSource::Inherited },
            note: (!asked).then(|| "The conversation is stored in this account's home, so it resumes under it.".to_owned()),
        });
    }
    if requested.is_some() {
        return Ok(LaunchAccount { account_id: validate_account_id(agent, requested)?, source: AccountSource::Requested, note: None });
    }
    if let Some(inherited) = json::non_empty(inherited) {
        return Ok(match validate_account_id(agent, Some(inherited)) {
            Ok(account_id) => LaunchAccount { account_id, source: AccountSource::Inherited, note: None },
            Err(_) => LaunchAccount {
                account_id: None,
                source: AccountSource::FamilyDefault,
                note: Some(format!("This chat's account is not usable with {} any more, so the family default was used.", agent.id)),
            },
        });
    }
    Ok(LaunchAccount { account_id: None, source: AccountSource::FamilyDefault, note: None })
}

/// A `cwd` argument inside the target project: absolute, or relative to the project; an existing directory. Containment is by REAL paths:
/// a symlink inside the project that leads elsewhere (in or out of the sandbox) is refused.
async fn cwd_in_project(api: &dyn DaemonApi, caller: Option<&ThreadCaller>, project_path: &str, input: &str) -> Result<String> {
    let cwd = resolve(&[&caller_host_path(caller, input, project_path)?]);
    let real = match assert_inside_fs_root(&api.fs_root(), &cwd).await {
        Err(error) if error.is::<FsSandboxError>() => {
            return Err(ToolError::new("PATH_NOT_ALLOWED", "cwd is not allowed (outside the sandbox).").into());
        }
        real => real?,
    };
    let root = real_path_in_sandbox(api, project_path).await;
    let inside = root.map(|root| relative(&root, &real)).is_some_and(|rel| !rel.starts_with("..") && !is_absolute(&rel));
    let shown = clip_text(input, MAX_ECHO_CHARS);
    if !inside {
        return Err(ToolError::new("PERMISSION_DENIED", format!("cwd \"{shown}\" is not inside the project the session opens in.")).into());
    }
    if !fs::stat(&real).await.is_ok_and(|info| info.is_directory()) {
        return Err(invalid(format!("cwd \"{shown}\" is not an existing directory.")));
    }
    Ok(cwd)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResumeArg {
    conversation_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateArgs {
    project: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    options: Option<IndexMap<String, ProviderOptionSelectionValue>>,
    runtime_mode: Option<RuntimeMode>,
    account_id: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
    resume: Option<ResumeArg>,
    prompt: Option<String>,
    reply: Option<ThreadReplyMode>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    timeout_seconds: Option<i64>,
    #[serde(default)]
    delegate: bool,
    profile: Option<String>,
}

/// The daemon's refusals of a launch's Agent Profile (`SessionProfileError` codes through the create route).
const PROFILE_REFUSALS: &[&str] = &["PROFILE_NOT_FOUND", "PROFILE_NOT_READY", "PROFILE_UNSUPPORTED_AGENT"];

/// Failures after which the create may still have happened (the daemon or the service behind it failed mid-request): the agent is told
/// to look before retrying, at the moment it decides (agents retried at once while the rule lived only in the instruction block).
const CREATE_OUTCOME_UNKNOWN: &[&str] = &["HOST_UNAVAILABLE", "INTERNAL"];
/// Appended to a [`CREATE_OUTCOME_UNKNOWN`] failure's message.
pub const CREATE_OUTCOME_UNKNOWN_HINT: &str = "The chat may have been opened anyway: check list_sessions before retrying.";

/// `POST /api/sessions` for a tool's create. Every tool launch is unattended: `chat.unattended`, and the profile,
/// when one is named, as `profile_id`. A profile that is gone or cannot be prepared fails the call, never Global, and its refusal names
/// the profile.
async fn post_create(
    api: &dyn DaemonApi,
    body: CreateSessionRequest,
    chat: CreateAgentChatSessionFields,
    profile: Option<&ResolvedProfile>,
) -> Result<SessionSummary> {
    let chat = CreateAgentChatSessionFields { unattended: Some(true), ..chat };
    let launch = CreateSessionRequest { chat: Some(chat), profile_id: profile.map(|profile| profile.id.clone()), ..body };
    let created = async {
        let opts = DaemonRequestOptions { body: Some(json::to_value(&launch)), ..Default::default() };
        read_session(expect_ok(api.request(DaemonMethod::Post, "/api/sessions", opts).await?)?)
    };
    created.await.map_err(|error| {
        let Some(ToolError { code, message, detail }) = error.downcast_ref::<ToolError>().cloned() else { return error };
        let message = match profile {
            Some(ResolvedProfile { name, .. }) if PROFILE_REFUSALS.contains(&code.as_str()) => format!(
                "Agent Profile \"{name}\" could not be used, so no chat was opened: {message} Fix the profile (Agent Profiles in the right rail), pick another, or leave `profile` out for Global."
            ),
            _ if CREATE_OUTCOME_UNKNOWN.contains(&code.as_str()) => format!("{message} {CREATE_OUTCOME_UNKNOWN_HINT}"),
            _ => return error,
        };
        ToolError { code, message, detail }.into()
    })
}

thread_local! {
    /// The last create of each line: a project's, by its canonical path, and a calling chat's, as `chat:<id>`.
    static CREATING: RefCell<HashMap<String, Promise<()>>> = RefCell::default();
}

/// A create's place in its lines, held until it drops.
struct CreateTurn {
    lines: Vec<String>,
    over: Deferred<()>,
}

impl Drop for CreateTurn {
    fn drop(&mut self) {
        let own = self.over.promise();
        CREATING.with_borrow_mut(|creating| {
            for line in &self.lines {
                if creating.get(line).is_some_and(|last| last.ptr_eq(&own)) {
                    creating.remove(line);
                }
            }
        });
        self.over.resolve(());
    }
}

/// `create` (the caps check and the create itself) once every earlier one of the same project or calling chat is over: calls made at
/// once would each count the open tabs before the others' are there, and all pass the cap.
pub async fn create_in_turn<T>(
    api: &dyn DaemonApi,
    project_path: &str,
    caller: Option<&ThreadCaller>,
    create: impl Future<Output = Result<T>>,
) -> Result<T> {
    let project = canonical_project(api, project_path).await.map_or_else(|| project_path.to_owned(), |project| project.canonical);
    let lines: Vec<String> = std::iter::once(project).chain(caller.map(|caller| format!("chat:{}", caller.thread_id))).collect();
    let over = Deferred::new();
    let earlier: Vec<Promise<()>> =
        CREATING.with_borrow_mut(|creating| lines.iter().filter_map(|line| creating.insert(line.clone(), over.promise())).collect());
    let _turn = CreateTurn { lines, over };
    for earlier in earlier {
        earlier.await;
    }
    create.await
}

/// The project a create opens in: the named one, else (chat) the caller's own.
async fn create_target(api: &dyn DaemonApi, caller: Option<&ThreadCaller>, project: Option<&str>) -> Result<String> {
    if let Some(project) = project {
        return Ok(resolve_project(api, project, caller).await?.path);
    }
    let Some(caller) = caller else { return Err(invalid("project is required: an absolute path or \"<workspace>/<project>\".")) };
    if caller.project_path.is_empty() {
        return Err(invalid("This chat belongs to no project: name the project to open the chat in (list_projects)."));
    }
    Ok(caller.project_path.clone())
}

/// The conversation a resume names, from the project's list; `None` when none is named.
async fn resume_row_for(api: &dyn DaemonApi, project_path: &str, resume: Option<&ResumeArg>) -> Result<Option<ResumeRow>> {
    let Some(ResumeArg { conversation_id }) = resume else { return Ok(None) };
    let query = [("path".to_owned(), project_path.to_owned())].into();
    let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
    // Rows of every CLI's own history, only cast in TS: an odd field, of this row or another, must not cost the resume.
    let res: Value = expect_ok(api.request(DaemonMethod::Get, "/api/agents/conversations", opts).await?)?;
    let mut rows = json::get_array(&res, &["conversations"]).into_iter().flatten();
    let Some(row) = rows.find(|row| json::get_str(row, &["id"]) == Some(conversation_id)) else {
        let id = clip_text(conversation_id, MAX_ECHO_CHARS);
        return Err(invalid(format!("No conversation \"{id}\" in this project; pick one from list_conversations.")));
    };
    let text = |key: &str| json::get_str(row, &[key]).unwrap_or_default().to_owned();
    Ok(Some(ResumeRow {
        id: conversation_id.clone(),
        agent: text("agentRefId"),
        title: text("title"),
        home: json::get_str(row, &["home"]).map(AgentConversationHome::from).unwrap_or(AgentConversationHome::System),
        account_id: Some(text("accountId")).filter(|id| !id.is_empty()),
    }))
}

/// Legacy models included: a launch may name one.
const WITH_LEGACY: LoadAgentsOptions = LoadAgentsOptions { include_legacy_models: true };

fn box_target(project_path: &str) -> DaemonChatBoxTarget {
    DaemonChatBoxTarget { project_path: project_path.to_owned(), thread_id: None }
}

/// The calling chat's own tab.
fn own_tab<'a>(sessions: &'a [SessionSummary], caller: &ThreadCaller) -> Result<&'a SessionSummary> {
    let tab = sessions.iter().find(|s| s.id == caller.thread_id);
    tab.ok_or_else(|| ToolError::new("THREAD_NOT_FOUND", "This chat thread is no longer open.").into())
}

/// What a chat's `create_session` would newly give a box ([`exposed_box`]): the account it really gets, named, inherited, forced by a
/// resume or the family default. `None`: no box, or nothing new to it.
async fn create_box_account(args: &CreateArgs, api: &dyn DaemonApi, caller: &ThreadCaller) -> Result<Option<BoxAccountExposure>> {
    let project_path = create_target(api, Some(caller), args.project.as_deref()).await?;
    let target = box_target(&project_path);
    if api.optional().boxes_of_chat.is_none_or(|boxes_of_chat| boxes_of_chat(&target).is_empty()) {
        return Ok(None);
    }
    let sessions = list_sessions(api, None).await?;
    let tab = own_tab(&sessions, caller)?;
    let resume = resume_row_for(api, &project_path, args.resume.as_ref()).await?;
    let ref_id = args.agent.as_ref().or(resume.as_ref().map(|resume| &resume.agent)).unwrap_or(&tab.ref_id);
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, ref_id)?;
    let inherited = tab.account_id.as_deref().filter(|_| *ref_id == tab.ref_id);
    let account = launch_account(agent, args.account_id.as_deref(), inherited, resume.as_ref())?;
    let account_id = account.account_id.unwrap_or_else(|| agent.default_account_id.clone());
    let Some(r#box) = exposed_box(api, &target, Some(&account_id)) else { return Ok(None) };
    let label = agent.accounts.iter().find(|account| account.id == account_id).map_or_else(|| account_id.clone(), |account| account.label.clone());
    Ok(Some(BoxAccountExposure { r#box, account_id, label, agent: agent.id.clone() }))
}

/// The reply mode a create asks for: chat `delegate` → notify, else none; `wait`/`notify` need a prompt.
fn create_reply(args: &CreateArgs, chat: bool) -> Result<ThreadReplyMode> {
    let reply = args.reply.unwrap_or(if chat && args.delegate { ThreadReplyMode::Notify } else { ThreadReplyMode::None });
    if reply != ThreadReplyMode::None && args.prompt.is_none() {
        return Err(invalid(format!("reply \"{reply}\" answers a prompt: give the first message in `prompt`.")));
    }
    Ok(reply)
}

async fn scope_create_session(args: CreateArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let api = &*ctx.api;
    let Some(caller) = ctx.caller.thread() else {
        external_reply(args.reply)?;
        return Ok(ScopeClaim::default());
    };
    if args.prompt.is_none() && args.resume.is_none() {
        return Err(invalid("prompt is required: the chat's first message, self-contained."));
    }
    create_reply(&args, true)?;
    // Turn policy (a) before any card: a mode broader than this chat's is refused at once, never a card the call could not honour.
    opened_thread_runtime_mode(caller.runtime_mode, args.runtime_mode)?;
    let path = create_target(api, Some(caller), args.project.as_deref()).await?;
    let Some(project) = canonical_project(api, &path).await else {
        let shown = clip_text(args.project.as_deref().unwrap_or(&path), MAX_ECHO_CHARS);
        return Err(ToolError::new("PROJECT_NOT_FOUND", format!("No project at \"{shown}\". Use list_projects.")).into());
    };
    let paths = match &args.cwd {
        Some(cwd) => Some(vec![resolve(&[&caller_host_path(Some(caller), cwd, &project.canonical)?])]),
        None => None,
    };
    Ok(ScopeClaim {
        // A resumed conversation's words come into a tab this chat can read.
        reads: if args.resume.is_some() { ScopeReads::Content } else { ScopeReads::None },
        // The first turn is agent-caused; the opened chat runs no broader than this one (turn policy a).
        causes_turn_in: if args.prompt.is_some() { vec![NEW_SESSION.to_owned()] } else { vec![] },
        paths,
        resolved: create_box_account(&args, api, caller).await?.map(|_| ACCOUNT_SPEND),
        projects: vec![project.canonical],
        ..Default::default()
    })
}

async fn approve_create_session(args: CreateArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let caller = ctx.caller.thread();
    let path = create_target(api, caller, args.project.as_deref()).await?;
    let place = match canonical_project(api, &path).await {
        Some(project) => format!("{}/{}", project.workspace, project.name),
        None => clip_text(&path, MAX_ECHO_CHARS),
    };
    let action = if args.delegate {
        "delegate a task to a new chat"
    } else if args.resume.is_some() {
        "resume a conversation"
    } else {
        "open a chat"
    };
    let mut rows = vec![row("Action", action), row("Project", &place), row("Agent", args.agent.as_deref().unwrap_or("this chat's"))];
    if let Some(model) = json::non_empty(args.model.as_deref()) {
        rows.push(row("Model", model));
    }
    if let Some(options) = &args.options {
        rows.push(row("Options", json::stringify(options)));
    }
    // The mode the chat will really get (an unknown caller mode opens the narrowest): what is approved is what runs.
    let mode = match caller {
        Some(caller) => opened_thread_runtime_mode(caller.runtime_mode, args.runtime_mode)?,
        None => args.runtime_mode.unwrap_or_else(|| default_runtime_mode_for(args.agent.as_deref().unwrap_or_default())),
    };
    rows.push(row("Permission mode", mode.as_str()));
    if let Some(account_id) = json::non_empty(args.account_id.as_deref()) {
        rows.push(row("Account", account_id));
    }
    rows.push(row("Agent Profile", args.profile.as_deref().unwrap_or("Global")));
    if let Some(cwd) = json::non_empty(args.cwd.as_deref()) {
        rows.push(row("Working directory", cwd));
    }
    if let Some(resume) = &args.resume {
        rows.push(row("Resume", &resume.conversation_id));
    }
    if args.prompt.is_some() {
        let default = if args.delegate { ThreadReplyMode::Notify } else { ThreadReplyMode::None };
        rows.push(row("Reply", args.reply.unwrap_or(default).as_str()));
    }
    let mut sections = vec![ApprovalPreviewSection::Fields { title: Some("Request".to_owned()), rows }];
    if let Some(prompt) = &args.prompt {
        sections.push(ApprovalPreviewSection::Text { title: Some("First message".to_owned()), text: prompt.clone(), partial: None });
    }
    let base = ApprovalPreview {
        title: format!("{} wants to open a chat in {place}", agent_label(&ctx.caller)),
        scope_label: format!("Project {place}"),
        sections,
        ..Default::default()
    };
    let Some(caller) = caller else { return Ok(base) };
    Ok(match create_box_account(&args, api, caller).await? {
        Some(exposure) => box_account_card(base, &exposure, caller),
        None => base,
    })
}

async fn run_create_session(args: CreateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    match ctx.caller.thread() {
        None => create_external(&args, &ctx).await,
        Some(caller) => create_from_chat(&args, &ctx, caller).await,
    }
}

/// A resume and an agent that disagree are refused.
fn check_resume_agent(resume: Option<&ResumeRow>, agent: Option<&str>) -> Result<()> {
    if let (Some(resume), Some(agent)) = (resume, json::non_empty(agent))
        && resume.agent != agent
    {
        return Err(invalid(format!("Conversation \"{}\" belongs to {}, not {agent}.", resume.id, resume.agent)));
    }
    Ok(())
}

fn check_enabled(agent: &AgentView, ref_id: &str) -> Result<()> {
    if !agent.enabled {
        return Err(invalid(format!("{ref_id} is not available on this host (not installed or disabled).")));
    }
    Ok(())
}

fn resume_field(resume: Option<&ResumeRow>) -> Option<CreateAgentChatResume> {
    let resume = resume?;
    let home = match resume.home {
        AgentConversationHome::System => AccountHomeKind::System,
        AgentConversationHome::Account => AccountHomeKind::Account,
        AgentConversationHome::Unknown(home) => AccountHomeKind::from(home),
    };
    Some(CreateAgentChatResume { home, conversation_id: resume.id.clone() })
}

/// `summary.accountId || account.accountId || "system"`.
fn account_got<'a>(summary: &'a SessionSummary, account: &'a LaunchAccount) -> &'a str {
    json::non_empty(summary.account_id.as_deref()).or(json::non_empty(account.account_id.as_deref())).unwrap_or("system")
}

const FIRST_MESSAGE_FAILED: &str = "its first message could not be sent";
const FIRST_MESSAGE_ADVICE: &str = "Send it with send_message; do not open another.";

async fn create_external(args: &CreateArgs, ctx: &CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let project_path = create_target(api, None, args.project.as_deref()).await?;
    let reply = create_reply(args, false)?;
    let resume = resume_row_for(api, &project_path, args.resume.as_ref()).await?;
    let resume = resume.as_ref();
    let ref_id = args.agent.as_deref().or(resume.map(|resume| resume.agent.as_str()));
    let Some(ref_id) = json::non_empty(ref_id) else { return Err(invalid("agent is required (see list_agents).")) };
    check_resume_agent(resume, args.agent.as_deref())?;
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, ref_id)?;
    check_enabled(agent, ref_id)?;
    let model = launch_model(agent, args.model.as_deref(), None)?;
    let selection = resolve_model_selection(agent, ModelSelectionInput { model: Some(&model.slug), options: args.options.as_ref(), current: None })?;
    let account = launch_account(agent, args.account_id.as_deref(), None, resume)?;
    let cwd = match &args.cwd {
        None => project_path.clone(),
        Some(cwd) => cwd_in_project(api, None, &project_path, cwd).await?,
    };
    let profile = match &args.profile {
        None => None,
        Some(profile) => resolve_profile_arg(api, profile).await?,
    };
    let account_id = account.account_id.clone().filter(|id| !id.is_empty());
    let chat = CreateAgentChatSessionFields {
        account_id: account_id.clone(),
        model_selection: Some(ModelSelection { instance_id: None, model: selection.model, options: Some(selection.options), origin: rt::Origin::new() }),
        runtime_mode: Some(args.runtime_mode.unwrap_or(agent.default_runtime_mode)),
        resume: resume_field(resume),
        ..Default::default()
    };
    let title = args.title.as_deref().or(json::non_empty(resume.map(|resume| resume.title.as_str()))).unwrap_or(&agent.name).to_owned();
    let body = CreateSessionRequest {
        kind: RegistryKind::AgentChat,
        ref_id: ref_id.to_owned(),
        project_path: Some(project_path.clone()),
        cwd: Some(cwd),
        title: Some(title),
        account_id,
        ..Default::default()
    };
    let create = async {
        let running = list_sessions(api, Some(&project_path)).await?.iter().filter(|s| s.status == SessionStatus::Running).count();
        if running >= MAX_RUNNING_SESSIONS_PER_PROJECT {
            let message = format!("{running} sessions are open in this project (limit {MAX_RUNNING_SESSIONS_PER_PROJECT}); close some first.");
            return Err(ToolError::new("SESSION_BUSY", message).into());
        }
        post_create(api, body, chat, profile.as_ref()).await
    };
    let summary = create_in_turn(api, &project_path, None, create).await?;
    let mut created = Map::new();
    set(&mut created, "sessionId", &summary.id);
    set(&mut created, "accountId", account_got(&summary, &account));
    set(&mut created, "accountSource", account.source);
    set_text(&mut created, "accountNote", account.note.as_deref());
    if model.is_legacy {
        set(&mut created, "isLegacy", true);
    }
    set(&mut created, "profile", &profile);
    if let Some(prompt) = &args.prompt {
        let first = async {
            let turn = TurnBody::new(prompt, InteractionMode::Default);
            let timeout_ms = seconds_to_ms(args.timeout_seconds.unwrap_or(DEFAULT_REPLY_WAIT_SECONDS));
            if reply != ThreadReplyMode::Wait {
                let checked = read_thread(api, &summary.id).await?;
                return Ok(object_of(&dispatch_turn(ctx, &summary.id, &checked, &turn, None).await?));
            }
            // As send_message: a `/goal` the host runs starts no turn to wait for, and answers in a row.
            if is_goal_command_text(prompt) && agent.supports.goals.as_ref().is_some_and(|goals| goals.command == AdapterGoalCommand::Host) {
                let checked = read_thread(api, &summary.id).await?;
                return Ok(object_of(&dispatch_goal_command(ctx, &summary.id, &checked, prompt, turn.interaction_mode, Some(timeout_ms)).await?));
            }
            dispatch_next_turn(ctx, &summary.id, turn, timeout_ms, None).await
        };
        let mut first = first.await.map_err(|error| created_but_failed(&summary.id, FIRST_MESSAGE_FAILED, &error, FIRST_MESSAGE_ADVICE))?;
        // The first turn's own detail is the session's: returned once, as `session`.
        let session = json::delete(&mut first, "session");
        set(&mut created, "firstTurn", first);
        if let Some(session) = session {
            set(&mut created, "session", session);
            return Ok(created);
        }
    }
    let session = chat_detail(api, &summary.id).await.map_err(|error| created_but_failed(&summary.id, "it could not be read", &error, ""))?;
    set(&mut created, "session", session);
    Ok(created)
}

/// A failure after the tab exists: the error names it, so the caller does not open a second one.
fn created_but_failed(session_id: &str, what: &str, error: &rt::Error, advice: &str) -> rt::Error {
    let failure = to_safe_tool_error(error).structured_content;
    let mut detail = match failure.detail {
        Some(Value::Object(detail)) => detail,
        _ => Map::new(),
    };
    set(&mut detail, "sessionId", session_id);
    set(&mut detail, "created", true);
    let advice = if advice.is_empty() { String::new() } else { format!(" {advice}") };
    ToolError::with_detail(failure.code, format!("Session {session_id} was created but {what}: {}{advice}", failure.message), detail).into()
}

/// The caps on what a chat may open: the project's open chats, this chat's unfinished children, agent depth. Returns the open sessions,
/// the chat's own tab among them.
async fn room_for_child(ctx: &CallContext, caller: &ThreadCaller, project_path: &str) -> Result<Vec<SessionSummary>> {
    let api = &*ctx.api;
    let sessions = list_sessions(api, None).await?;
    own_tab(&sessions, caller)?;
    let canonical = canonical_project(api, project_path).await.map(|project| project.canonical);
    let mut roots: HashMap<&str, Option<String>> = HashMap::new();
    let mut running = 0;
    for s in sessions.iter().filter(|tab| tab.status == SessionStatus::Running) {
        if !roots.contains_key(s.project_path.as_str()) {
            roots.insert(&s.project_path, canonical_project(api, &s.project_path).await.map(|project| project.canonical));
        }
        if s.project_path == project_path || (canonical.is_some() && roots.get(s.project_path.as_str()) == Some(&canonical)) {
            running += 1;
        }
    }
    if running >= MAX_RUNNING_SESSIONS_PER_PROJECT {
        let message = format!("{running} chats are open in that project (limit {MAX_RUNNING_SESSIONS_PER_PROJECT}); the user has to close some first.");
        return Err(ToolError::new("SESSION_BUSY", message).into());
    }
    let now = ctx.now();
    let own_child = |s: &&SessionSummary| s.lineage.as_ref().is_some_and(|lineage| lineage.parent_thread_id == caller.thread_id && lineage.agent_created);
    let open = sessions.iter().filter(own_child).filter(|s| unfinished(s, now)).count();
    if open >= MAX_OPEN_CHILDREN {
        let message = format!(
            "This chat already has {open} unfinished chats it opened (limit {MAX_OPEN_CHILDREN}). Wait for their replies, or stop one with control_session."
        );
        return Err(ToolError::new("DELEGATION_LIMIT", message).into());
    }
    let depth = agent_depth(&sessions, &caller.thread_id) + 1;
    if depth > MAX_AGENT_DEPTH {
        let plural = if depth == 2 { "" } else { "s" };
        let message = format!(
            "This chat was itself opened by another agent {} level{plural} deep; agents may open chats only {MAX_AGENT_DEPTH} levels deep. Do the work here, or report back.",
            depth - 1
        );
        return Err(ToolError::new("DELEGATION_LIMIT", message).into());
    }
    Ok(sessions)
}

async fn create_from_chat(args: &CreateArgs, ctx: &CallContext, caller: &ThreadCaller) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let project_path = create_target(api, Some(caller), args.project.as_deref()).await?;
    let reply = create_reply(args, true)?;
    let sessions = room_for_child(ctx, caller, &project_path).await?;
    let tab = own_tab(&sessions, caller)?;
    let resume = resume_row_for(api, &project_path, args.resume.as_ref()).await?;
    let resume = resume.as_ref();
    let ref_id = args.agent.as_deref().or(resume.map(|resume| resume.agent.as_str())).unwrap_or(&tab.ref_id);
    check_resume_agent(resume, args.agent.as_deref())?;
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, ref_id)?;
    check_enabled(agent, ref_id)?;
    // Turn policy (a): this chat's permission mode, or a narrower one, never broader.
    let runtime_mode = opened_thread_runtime_mode(caller.runtime_mode, args.runtime_mode)?;
    // Turn policy (b): a planning caller's first turn plans too; an agent with no plan mode is refused.
    let interaction_mode = ctx.turn.interaction_mode;
    let planned = args.prompt.is_some() && interaction_mode == InteractionMode::Plan;
    if planned && !agent.supports.plan_mode {
        let message = format!("You are planning and {ref_id} has no plan mode, so it cannot be given work from here. Propose it in your plan instead.");
        return Err(ToolError::new("PERMISSION_DENIED", message).into());
    }
    let same_agent = ref_id == tab.ref_id;
    let current = if same_agent { Some(read_thread_head(api, &caller.thread_id, &ThreadHeadQuery::default()).await?.head.model_selection) } else { None };
    let model = launch_model(agent, args.model.as_deref(), current.as_ref().map(|current| current.model.as_str()))?;
    let input = ModelSelectionInput { model: Some(&model.slug), options: args.options.as_ref(), current: current.as_ref() };
    let selection = resolve_model_selection(agent, input)?;
    let mut account = launch_account(agent, args.account_id.as_deref(), tab.account_id.as_deref().filter(|_| same_agent), resume)?;
    // What the card approved is what runs; an account new to a box runs only with a card.
    if let Some(pinned) = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref()?.get(BOX_ACCOUNT_PIN)) {
        account.account_id = Some(pinned.clone());
    }
    let launched = account.account_id.as_deref().unwrap_or(&agent.default_account_id);
    require_box_account_card(ctx, &box_target(&project_path), Some(launched), "create_session")?;
    let own_project = canonical_project(api, &project_path).await.is_some_and(|project| project.canonical == caller.project_path);
    let cwd = match &args.cwd {
        Some(cwd) => cwd_in_project(api, Some(caller), &project_path, cwd).await?,
        None if own_project && !caller.cwd.is_empty() => caller.cwd.clone(),
        None => project_path.clone(),
    };
    let profile = match &args.profile {
        None => None,
        Some(profile) => resolve_profile_arg(api, profile).await?,
    };
    let account_id = account.account_id.clone().filter(|id| !id.is_empty());
    let options: IndexMap<String, ProviderOptionSelectionValue> = selection.options.iter().map(|option| (option.id.clone(), option.value.clone())).collect();
    let chat = CreateAgentChatSessionFields {
        account_id: account_id.clone(),
        model_selection: Some(ModelSelection { instance_id: None, model: selection.model.clone(), options: Some(selection.options), origin: rt::Origin::new() }),
        runtime_mode: Some(runtime_mode),
        resume: resume_field(resume),
        // The caller's own child: honoured because this request's principal is the caller's agent.
        lineage: Some(CreateAgentChatLineage {
            parent_thread_id: caller.thread_id.clone(),
            relation: if args.delegate { CreateAgentChatRelation::Delegate } else { CreateAgentChatRelation::Opened },
            agent_created: true,
        }),
        ..Default::default()
    };
    let title = match (&args.title, json::non_empty(resume.map(|resume| resume.title.as_str())), &args.prompt) {
        (Some(title), ..) => title.clone(),
        (None, Some(title), _) => title.to_owned(),
        (None, None, Some(prompt)) if args.delegate => delegate_title(prompt),
        _ => agent.name.clone(),
    };
    let body = CreateSessionRequest {
        kind: RegistryKind::AgentChat,
        ref_id: ref_id.to_owned(),
        project_path: Some(project_path.clone()),
        cwd: Some(cwd),
        title: Some(title),
        account_id,
        ..Default::default()
    };
    let create = async {
        // The chats opened since the first check count too.
        room_for_child(ctx, caller, &project_path).await?;
        post_create(api, body, chat, profile.as_ref()).await
    };
    let summary = create_in_turn(api, &project_path, Some(caller), create).await?;
    let relation = if args.delegate { ThreadToolRelation::Delegate } else { ThreadToolRelation::Opened };
    let mut created = Map::new();
    set(&mut created, "sessionId", &summary.id);
    set(&mut created, "title", &summary.title);
    set(&mut created, "agent", ref_id);
    set(&mut created, "model", selection.model);
    if model.is_legacy {
        set(&mut created, "isLegacy", true);
    }
    set(&mut created, "options", options);
    set(&mut created, "runtimeMode", runtime_mode);
    set(&mut created, "accountId", account_got(&summary, &account));
    set(&mut created, "accountSource", account.source);
    set_text(&mut created, "accountNote", account.note.as_deref());
    set(&mut created, "profile", &profile);
    set(&mut created, "relation", relation);
    if planned {
        set(&mut created, "planMode", true);
    }
    let reference = {
        let mut sessions = sessions.clone();
        sessions.push(summary.clone());
        chat_thread_ref(&ctx.caller, &sessions, &summary, Some(relation))
    };
    let Some(prompt) = &args.prompt else {
        spread(&mut created, reference);
        return Ok(created);
    };
    let origin = if args.delegate { ThreadMessageOrigin::Delegated } else { ThreadMessageOrigin::Opened };
    let text = provenance_for(ctx, caller, origin, prompt, reply, runtime_mode);
    let first = async {
        if reply == ThreadReplyMode::None {
            // The context marks that the message is the calling chat's, not the user's.
            let context = vec![thread_message_context(&caller.thread_id)];
            let turn = TurnBody { context, caused_by: ctx.turn.caused_by.clone(), ..TurnBody::new(text, interaction_mode) };
            let seq = send_command(api, &summary.id, AgentChatCommandName::Turn, turn.command(), SendCommandOptions::default()).await?.seq;
            let mut sent = Map::new();
            set(&mut sent, "outcome", "sent");
            set(&mut sent, "seq", seq);
            return Ok(sent);
        }
        let target = Target { id: summary.id.clone(), title: summary.title.clone() };
        let timeout_seconds = args.timeout_seconds.unwrap_or(DEFAULT_REPLY_WAIT_SECONDS);
        let input = ConverseInput { text, reply, origin, interaction_mode, attachments: vec![], timeout_seconds, tool: "create_session" };
        converse(ctx, caller, &target, input).await
    };
    let mut first = first.await.map_err(|error| created_but_failed(&summary.id, FIRST_MESSAGE_FAILED, &error, FIRST_MESSAGE_ADVICE))?;
    let mut result = Map::new();
    if let Some(notice) = json::delete(&mut first, "notice") {
        set(&mut result, "notice", notice);
    }
    spread(&mut result, created);
    spread(&mut result, first);
    spread(&mut result, reference);
    Ok(result)
}

fn build_create_session() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "create_session".to_owned(),
        title: "Open a chat session".to_owned(),
        description: "Open an agent chat tab in a project, or resume a conversation (list_conversations). Agents, models, options, modes, accounts: list_agents. With `prompt` it starts at once: reply \"wait\" returns that turn's final reply (or at timeoutSeconds), \"none\" returns at once. The result says the model (isLegacy), mode, account and accountSource (requested, inherited, family-default) and Agent Profile it got. A `profile` that is missing or cannot be prepared fails the call, never Global.".to_owned(),
        input: z::shape([
            ("project", z::string().min(1).optional().describe("Path or \"workspace/project\".")),
            ("agent", z::string().min(1).max(64).optional().describe("From list_agents.")),
            // min(1): an empty model would read as none, so the default model would launch in its place.
            ("model", z::string().min(1).max(200).optional()),
            ("options", OPTIONS_SCHEMA.optional()),
            ("runtimeMode", RUNTIME_MODE_SCHEMA.optional()),
            ("accountId", z::string().min(1).max(200).optional().describe("From list_agents, or \"system\".")),
            ("title", z::string().trim().min(1).max(300).optional()),
            ("cwd", z::string().min(1).optional().describe("Inside the project; default: the project.")),
            ("resume", z::object([("conversationId", z::string().min(1))]).optional().describe("From list_conversations.")),
            ("prompt", z::string().trim().min(1).max(CHAT_TEXT_MAX_CHARS as i64).optional()),
            ("reply", REPLY_FIELD.optional()),
            ("timeoutSeconds", TIMEOUT_SECONDS_FIELD.clone()),
            ("delegate", z::boolean().optional()),
            ("profile", z::string().trim().min(1).max(200).optional().describe("Agent Profile id or name (list_agents profiles). Default: Global.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        annotations: MUTATING,
    };
    define_tool(
        OrquesterTool::new(spec, scope_create_session, run_create_session)
            .with_chat_note("Defaults: this chat's project, agent, mode (only narrower) and, same agent, model, options, account. `prompt` (self-contained) required unless resuming. reply \"notify\": its final reply reaches you later as a message. `delegate: true` for work you hand off (a subtask, another agent's review or opinion): its final reply is the result (reply default \"notify\", else \"none\"). Max 6 unfinished chats you opened, 2 levels deep.")
            .with_external_note("`project` is required; runtimeMode defaults to the agent's defaultRuntimeMode from list_agents, reply to \"none\".")
            .with_chat_only_input(&["delegate"])
            // Only a chat's call that gives a box a new account spends (looked up by `scope`).
            .with_spend_family(PerCall::by(|_: &CreateArgs, scope| scope.resolved?.spend_family))
            .with_approval(approve_create_session),
    )
}

thread_local! {
    static SEND_MESSAGE: AnyOrquesterTool = build_send_message();
    static CREATE_SESSION: AnyOrquesterTool = build_create_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([create_session_tool(), send_message_tool()]);
}

/// `send_message`: every call returns the same tool, the one in [`messages_family`].
pub fn send_message_tool() -> AnyOrquesterTool {
    SEND_MESSAGE.with(Rc::clone)
}

/// `create_session`: every call returns the same tool, the one in [`messages_family`].
pub fn create_session_tool() -> AnyOrquesterTool {
    CREATE_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools. `read_transcript` is the sessions family's
/// (`sessions.rs`).
pub fn messages_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "messages_test.rs"]
mod messages_test;
