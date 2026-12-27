//! Port of apps/daemon/src/mcp/tools/sessions.ts
//!
//! Catalog family module `sessions` (Sessions: reads and lifecycle): list_sessions, get_session, read_transcript, get_turn_diff,
//! update_session, control_session (unified MCP design 2026-10-15 §4 rows 4–6, 8, 11, 12; §4.1; §5; §13 a–c). `create_session` is the
//! conversation family's (`messages.rs`).
//!
//! The scope claim of a session-addressed call, content rights (§5.2, §13 a), the chat result frame (§4.3) and the boundary cards
//! (§7.1) are shared with every session-addressed family (`session_access.rs`).
use super::session_access::{
    SessionCardMore, by_attention, canonical_projects, chat_frame, chat_notice, chat_thread_ref, has_content_rights, project_card, session_among_tabs,
    session_card, session_claim,
};
use super::{object_of, row, set, spread};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{RegistryKind, SYSTEM_ACCOUNT_ID, SessionActivityState, SessionSummary, ToolsetId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, AgentGoalStatus, CheckpointFile, ModelSelection, PendingRequests, ProviderOptionSelection, ProviderOptionSelectionValue, RUNTIME_MODES,
    RuntimeMode, StartedTurn, ThreadActivityItem, ThreadGoal, ThreadHeadQuery, ThreadHeadResponse, ThreadItem, ThreadLineageRelation, ThreadSessionState,
    ThreadSessionStatus, ThreadSnapshotPayload, TurnDiffResponse, TurnState, UNTRUSTED_NOTICE, agent_chat_routes, is_settled_conversation_compaction,
    started_turns,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonChatBoxTarget, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, fit_json_bytes, json_bytes, result_bytes, to_safe_tool_error};
use orq_mcp_2::mcp::addressing::{CanonicalProject, canonical_project, resolve_project};
use orq_mcp_3::mcp::agents::{LoadAgentsOptions, ModelSelectionInput, ResolvedSelection, find_agent, load_agents, resolve_model_selection, validate_account_id};
use orq_mcp_3::mcp::transcript::{TranscriptInclude, TranscriptOptions, TranscriptResult, TranscriptUnavailable, transcript_entries, transcript_range};
use orq_mcp_4::mcp::reads::{SendCommandName, SendCommandOptions, find_session, list_sessions, read_thread, read_thread_head, require_chat_session, send_command};
use orq_mcp_4::mcp::views::{
    CONTENT_OMITTED_HINT, build_view_context, chat_detail, detail_without_content, fit_detail, row_without_content, session_detail, session_view,
};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, DESTRUCTIVE, MUTATING_IDEMPOTENT, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ScopeContext,
    ScopeReads, ScopeSelf, Tier, ToolAnnotations, ToolResultKind, ToolSpec, define_tool,
};
use orq_mcp_gate_1::mcp::gate::turn_policy::runtime_modes_up_to;
use orq_mcp_tools_1::mcp::history::{ReadOlderHistoryOptions, read_older_history, unavailable_hint};
use orq_mcp_tools_1::mcp::tools::boxes::{ACCOUNT_SPEND, BoxAccountExposure, box_account_card, exposed_box, require_box_account_card};
use rt::events::Subscription;
use rt::json::{self, Map, Value};
use rt::time::{Timer, monotonic_ms, set_timeout};
use rt::{Deferred, Result, intl, num, str16, uri};
use serde::Deserialize;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::rc::Rc;
use zod::{ZodRawShape, z};

/// The most running tabs a project may hold before a tool opens another (`create_session`, `fork_session`; spec §5.6).
pub const MAX_RUNNING_SESSIONS_PER_PROJECT: usize = 24;

zod::schema! {
    /// A permission mode, as create_session and update_session take it (also the session tools' thread_create / delegate_task). Reads
    /// as a `RuntimeMode`.
    pub static RUNTIME_MODE_SCHEMA = z::enum_(RUNTIME_MODES.iter().map(|mode| mode.as_str()));
    /// Model options by id, as create_session and update_session take them (also the session tools' thread_create / delegate_task).
    /// Reads as an `IndexMap<String, ProviderOptionSelectionValue>`.
    pub static OPTIONS_SCHEMA = z::record_of(z::union([z::string(), z::boolean()])).describe("By id, e.g. {\"effort\":\"high\"}; `effort` works for every agent.");
    /// The session a call names (§9.5: shared field texts stay short).
    pub static SESSION_ID_FIELD = z::string().min(1).describe("The session id (list_sessions).");
}

// --- Turn and goal state (shared by update_session and control_session) ---

/// What these checks read of a thread: its head or its whole snapshot alike.
#[derive(Clone, Copy)]
struct ThreadState<'a> {
    session: &'a ThreadSessionState,
    goal: Option<&'a ThreadGoal>,
    pending: &'a PendingRequests,
}

impl<'a> From<&'a ThreadHeadResponse> for ThreadState<'a> {
    fn from(thread: &'a ThreadHeadResponse) -> Self {
        Self { session: &thread.head.session, goal: thread.goal.as_ref(), pending: &thread.pending }
    }
}

impl<'a> From<&'a ThreadSnapshotPayload> for ThreadState<'a> {
    fn from(snap: &'a ThreadSnapshotPayload) -> Self {
        Self { session: &snap.head.session, goal: snap.goal.as_ref().and_then(Option::as_ref), pending: &snap.pending }
    }
}

/// A turn is starting or running. The summary can trail the host by a beat, so the thread head just read counts too: the fields the
/// host's own `identity_switch_refusal` reads.
fn is_turn_active<'a>(s: &SessionSummary, snap: impl Into<ThreadState<'a>>) -> bool {
    let latest = s.latest_turn.as_ref().and_then(Option::as_ref).map(|turn| turn.state);
    if matches!(s.chat_session_status, Some(ThreadSessionStatus::Starting | ThreadSessionStatus::Running))
        || matches!(latest, Some(TurnState::Running | TurnState::Pending))
    {
        return true;
    }
    let session = snap.into().session;
    matches!(session.status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running) || session.active_turn_id.is_some()
}

/// The goal continues (goals §4.7): the summary's `continuing` (the host's own predicate, grace included) while the thread just read
/// still holds the goal `active`. The summary trails the host by up to one poll (right after a `/goal pause` it can still say
/// continuing), and the host reports a goal continuing only while it is active, or while an Orquester update holds it
/// ([`goal_held_for_update`]).
fn goal_continuing(s: &SessionSummary, snap: ThreadState<'_>) -> bool {
    let continuing = s.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing);
    (continuing && snap.goal.is_some_and(|goal| goal.status == AgentGoalStatus::Active)) || goal_held_for_update(s, snap)
}

/// Goals §5.7: an Orquester update holds the goal: paused between two of its turns, and set going again by the agent host itself once
/// it has restarted. The host reports it `paused` and continuing, and the thread just read holds it `paused`: the GUI's "paused for
/// update" (`isGoalHeldForUpdate`).
fn goal_held_for_update(s: &SessionSummary, snap: ThreadState<'_>) -> bool {
    s.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing && goal.status == AgentGoalStatus::Paused)
        && snap.goal.is_some_and(|goal| goal.status == AgentGoalStatus::Paused)
}

/// The GUI's `canSwitchChatAccount` / the host's `identity_switch_refusal`; the host stays authoritative.
fn switch_refusal(s: &SessionSummary, snap: ThreadState<'_>) -> Option<&'static str> {
    // Goals §5.7: the host refuses the switch while it holds the goal, which it will set going again by itself, and then it continues,
    // and is refused anyway: waiting never opens the switch. Any `/goal` but `status` takes the goal back from the hold and leaves it
    // paused, and a paused goal may switch (the host's `GOAL_HELD_SWITCH_REFUSAL`).
    if goal_held_for_update(s, snap) {
        return Some("The goal is held for an Orquester update and resumes by itself once the agent host has restarted, when it continues again. Take it back first — send_message \"/goal pause\" keeps it paused — then switch accounts.");
    }
    // Goals §5.5, ahead of the turn check as on the host: between a continuing goal's turns idle never comes, so "wait for the turn" is
    // advice that never comes true, and a switch let through between two of them would be the host's 409 only after the other fields
    // were written. A `/goal pause` only stops the NEXT turn; an interrupt stops both.
    if goal_continuing(s, snap) {
        return Some("Pause the goal before switching accounts: control_session {action: \"interrupt\"} pauses it and stops the running turn (or send_message \"/goal pause\", then let the turn finish).");
    }
    if is_turn_active(s, snap) {
        return Some("Wait for the agent to finish the current turn before switching accounts.");
    }
    if s.has_pending_approvals == Some(true)
        || s.has_pending_user_input == Some(true)
        || !snap.pending.approvals.is_empty()
        || !snap.pending.user_inputs.is_empty()
    {
        return Some("Answer the agent's open request before switching accounts.");
    }
    if s.background_liveness.flatten().is_some() {
        return Some("Wait for the background work to finish before switching accounts.");
    }
    None
}

fn same_selection(a: &ResolvedSelection, b: &ModelSelection) -> bool {
    let norm = |options: &[ProviderOptionSelection]| {
        let mut options = options.to_vec();
        options.sort_by(|x, y| intl::locale_compare(&x.id, &y.id));
        options
    };
    a.model == b.model && norm(&a.options) == norm(b.options.as_deref().unwrap_or_default())
}

/// An error's detail as fields to merge into ours: an object's own fields; anything else rides as `cause`.
fn detail_fields(detail: Option<Value>) -> Map<String, Value> {
    match detail {
        None => Map::new(),
        Some(Value::Object(fields)) => fields,
        Some(cause) => Map::from_iter([("cause".to_owned(), cause)]),
    }
}

/// The data every tool here shares: both audiences, a JSON result.
fn session_tool<A>(name: &str, title: &str, description: &str, toolset: ToolsetId, tier: Tier, annotations: ToolAnnotations, input: ZodRawShape) -> ToolSpec<A> {
    ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input,
        audiences: vec![Audience::External, Audience::Chat],
        toolset,
        tier: tier.into(),
        annotations,
        result_kind: ToolResultKind::Json,
    }
}

/// The claim of a read of one session, the caller itself allowed.
fn reading(reads: ScopeReads) -> ScopeClaim {
    ScopeClaim { reads, self_: Some(ScopeSelf::Allow), ..Default::default() }
}

/// `{ ...frame.before, ...data, ...frame.after }`.
fn framed(before: Map<String, Value>, data: Map<String, Value>, after: Map<String, Value>) -> Map<String, Value> {
    let mut result = before;
    spread(&mut result, data);
    spread(&mut result, after);
    result
}

// --- list_sessions ---

rt::string_enum! {
    /// list_sessions' `kind`.
    enum ListKind { Chat = "chat", Terminal = "terminal", All = "all" }
}

#[derive(Deserialize)]
struct ListArgs {
    project: Option<String>,
    kind: ListKind,
    attention: bool,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    limit: Option<i64>,
}

async fn scope_list_sessions(args: ListArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let claim = ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() };
    // "all" is narrowed in run, never carded (a fan-out over unknown projects cannot be judged on one card, §13 b).
    let Some(caller) = ctx.caller.thread().filter(|_| args.project.as_deref() != Some("all")) else { return Ok(claim) };
    let projects = match &args.project {
        Some(project) => vec![resolve_project(&*ctx.api, project, Some(caller)).await?.path],
        None if caller.project_path.is_empty() => vec![],
        None => vec![caller.project_path.clone()],
    };
    Ok(ScopeClaim { projects, ..claim })
}

async fn run_list_sessions(args: ListArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let caller = ctx.caller.thread();
    let all = args.project.as_deref() == Some("all");
    // An empty project is refused by `resolve_project`, never "every project", as wait_for_session tests it.
    let project_path = match args.project.as_deref().filter(|_| !all) {
        Some(project) => Some(resolve_project(api, project, caller).await?.path),
        None => None,
    };
    let view = build_view_context(api).await?;
    let mut sessions = list_sessions(api, project_path.as_deref()).await?;
    let mut frame = Map::new();
    let projects = if caller.is_some() { canonical_projects(api, &sessions).await } else { IndexMap::new() };
    let project_of = |s: &SessionSummary| -> Option<&CanonicalProject> { projects.get(&s.project_path)?.as_ref() };
    if let Some(caller) = caller {
        let is_self = |s: &SessionSummary| s.id == caller.thread_id;
        if all && caller.runtime_mode != RuntimeMode::FullAccess {
            // Below Full access another workspace's metadata needs a card (§5.2, ruling S13): "all" is this workspace's, and the chats
            // this chat created, wherever they are: they are its own work (§13 c).
            let own_child =
                |s: &SessionSummary| s.lineage.as_ref().is_some_and(|lineage| lineage.parent_thread_id == caller.thread_id && lineage.agent_created);
            let in_workspace = |s: &SessionSummary| {
                is_self(s)
                    || own_child(s)
                    || (!caller.project_path.is_empty()
                        && !caller.workspace.is_empty()
                        && project_of(s).is_some_and(|project| project.workspace == caller.workspace))
            };
            // Counted: the projects with chat tabs left out (a project with only terminals is no chat the caller misses).
            let left_out = sessions.iter().filter(|s| s.kind == RegistryKind::AgentChat && !in_workspace(s));
            let excluded = left_out.filter_map(&project_of).map(|project| project.canonical.as_str()).collect::<IndexSet<_>>().len();
            sessions.retain(in_workspace);
            set(&mut frame, "listed", "workspace");
            if excluded > 0 {
                set(&mut frame, "excludedProjects", excluded);
            }
        } else if all {
            set(&mut frame, "listed", "all");
        } else if project_path.is_none() {
            sessions.retain(|s| {
                is_self(s) || (!caller.project_path.is_empty() && project_of(s).is_some_and(|project| project.canonical == caller.project_path))
            });
        }
    }
    if args.kind != ListKind::All {
        sessions.retain(|s| (args.kind == ListKind::Chat) == (s.kind == RegistryKind::AgentChat));
    }
    if args.attention {
        sessions.retain(|s| s.activity.as_ref().is_some_and(|activity| activity.attention.is_some() || activity.state == SessionActivityState::Waiting));
        // The Attention Center's order, wait_for_session's own comparator: "what just called for me" first.
        sessions.sort_by(by_attention);
    } else {
        sessions.sort_by(|a, b| intl::locale_compare(&a.project_path, &b.project_path).then(a.order.cmp(&b.order)));
    }
    let limit = args.limit.and_then(|limit| usize::try_from(limit).ok()).unwrap_or(usize::MAX);
    let mut omitted = false;
    let mut others_words = false;
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    for s in sessions.iter().take(limit) {
        let row = session_view(s, &view);
        let Some(caller) = caller else {
            rows.push(object_of(&row));
            continue;
        };
        let is_self = s.id == caller.thread_id;
        if has_content_rights(caller, project_of(s), is_self) {
            // A goal's objective is another chat's words (§4.3): the list then opens with the notice.
            if !is_self && row.chat.as_ref().is_some_and(|chat| chat.goal.is_some()) {
                others_words = true;
            }
            let mut own = object_of(&row);
            if is_self {
                set(&mut own, "self", true);
            }
            rows.push(own);
        } else {
            omitted = true;
            rows.push(row_without_content(&row));
        }
    }
    let mut result = Map::new();
    if others_words {
        set(&mut result, "notice", UNTRUSTED_NOTICE);
    }
    set(&mut result, "sessions", &rows);
    if rows.len() < sessions.len() {
        set(&mut result, "more", sessions.len() - rows.len());
    }
    spread(&mut result, frame);
    if omitted {
        set(&mut result, "hint", format!("Rows marked contentOmitted leave out the goal's text: {CONTENT_OMITTED_HINT}."));
    }
    Ok(result)
}

fn list_sessions_tool() -> AnyOrquesterTool {
    let spec = session_tool(
        "list_sessions",
        "List sessions",
        "Open tabs (chats, terminals): status, attention and why, lineage, a chat's Agent Profile (null: Global). attention:true: only tabs needing the user.",
        ToolsetId::Core,
        Tier::Read,
        READ_ONLY,
        z::shape([
            ("project", z::string().optional().describe("\"ws/project\", a path, or \"all\" (every project you may see).")),
            ("kind", z::enum_(["chat", "terminal", "all"]).default("all")),
            ("attention", z::boolean().default(false)),
            ("limit", z::number().int().min(1).max(500).optional()),
        ]),
    );
    define_tool(
        OrquesterTool::new(spec, scope_list_sessions, run_list_sessions)
            .with_external_note("Default: every project.")
            .with_approval(async |args: ListArgs, ctx| project_card(&ctx, args.project.as_deref().unwrap_or_default(), "list the chats of", vec![]).await),
    )
}

// --- get_session ---

/// The most children get_session lists; `childrenOmitted` counts the rest.
const MAX_LINEAGE_CHILDREN: usize = 50;

/// `SessionLineageResponse`, its parts as the daemon sent them: the result passes them on, and leaves out one that is missing.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LineageAnswer {
    lineage: Option<Value>,
    #[serde(default, deserialize_with = "rt::serde_ext::present")]
    parent: Option<Value>,
    children: Vec<Value>,
    #[serde(default, deserialize_with = "rt::serde_ext::present")]
    pending_merges: Option<Value>,
}

async fn read_lineage(api: &dyn DaemonApi, session_id: &str) -> Result<LineageAnswer> {
    expect_ok(api.request(DaemonMethod::Get, &agent_chat_routes::lineage(session_id), DaemonRequestOptions::default()).await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionArgs {
    session_id: String,
}

async fn run_get_session(args: SessionArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let tabs = session_among_tabs(api, &args.session_id).await?;
    let summary = &tabs.summary;
    let reference = chat_thread_ref(&ctx.caller, &tabs.sessions, summary, None);
    if summary.kind != RegistryKind::AgentChat {
        let mut result = Map::new();
        set(&mut result, "session", session_view(summary, &build_view_context(api).await?));
        spread(&mut result, reference);
        return Ok(result);
    }
    let readable = match ctx.caller.thread() {
        Some(caller) => has_content_rights(caller, canonical_project(api, &summary.project_path).await.as_ref(), summary.id == caller.thread_id),
        None => true,
    };
    let (snap, view, lineage) = rt::promise::finish3(read_thread(api, &args.session_id), build_view_context(api), read_lineage(api, &args.session_id)).await?;
    let LineageAnswer { lineage: link, parent, mut children, mut pending_merges } = lineage;
    let mut lineage_view = object_of(&link);
    json::delete(&mut lineage_view, "parentThreadId");
    if let Some(parent) = parent {
        set(&mut lineage_view, "parent", parent);
    }
    let count = children.len();
    children.truncate(MAX_LINEAGE_CHILDREN);
    set(&mut lineage_view, "children", &children);
    if count > children.len() {
        set(&mut lineage_view, "childrenOmitted", count - children.len());
    }
    // A queued delivery's preview is another chat's words: content.
    if !readable {
        for merge in pending_merges.iter_mut().filter_map(Value::as_array_mut).flatten().filter_map(Value::as_object_mut) {
            json::delete(merge, "preview");
            json::delete(merge, "error");
        }
    }
    let mut beside = Map::new();
    set(&mut beside, "lineageView", &lineage_view);
    if let Some(merges) = &pending_merges {
        set(&mut beside, "pendingDeliveries", merges);
    }
    // The detail gets what the result leaves beside the lineage (ok()'s cap less a margin for the frame).
    let mut detail = fit_detail(session_detail(summary, &snap, &view), MAX_RESULT_BYTES - 1_000 - result_bytes(&beside));
    // §8.5: a delegate's final reply IS its task's result, once the turn that produced it settled.
    let delegate = summary.lineage.as_ref().is_some_and(|lineage| lineage.relation == ThreadLineageRelation::Delegate);
    let reply = if delegate && !is_turn_active(summary, &snap) { detail.last_reply.take() } else { None };
    let mut result = if readable { chat_notice(&ctx.caller, &summary.id) } else { Map::new() };
    set(&mut result, "session", if readable { object_of(&detail) } else { detail_without_content(&detail) });
    set(&mut result, "lineage", lineage_view);
    if let Some(merges) = pending_merges {
        set(&mut result, "pendingDeliveries", merges);
    }
    if let Some(reply) = reply.filter(|_| readable) {
        let mut task = Map::new();
        set(&mut task, "text", reply.text);
        set(&mut task, "turnId", reply.turn_id);
        if reply.truncated {
            set(&mut task, "truncated", true);
        }
        set(&mut result, "result", task);
    }
    if !readable {
        set(&mut result, "contentOmitted", true);
        set(&mut result, "hint", CONTENT_OMITTED_HINT);
    }
    spread(&mut result, reference);
    Ok(result)
}

fn get_session() -> AnyOrquesterTool {
    let spec = session_tool(
        "get_session",
        "Get session",
        "One session: status, settings (Agent Profile included), pending requests (ids, options), plan, subagents, context meter, last reply (a delegate's: result), lineage, pending deliveries.",
        ToolsetId::Core,
        Tier::Read,
        READ_ONLY,
        z::shape([("sessionId", SESSION_ID_FIELD.clone())]),
    );
    let scope = async |args: SessionArgs, ctx: ScopeContext| session_claim(&ctx, &args.session_id, reading(ScopeReads::Metadata)).await;
    define_tool(
        OrquesterTool::new(spec, scope, run_get_session)
            .with_chat_note("Without content access: metadata only.")
            .with_approval(async |args: SessionArgs, ctx| {
                session_card(&ctx, &args.session_id, "read the status of", vec![], SessionCardMore::default()).await
            }),
    )
}

// --- read_transcript ---

/// read_transcript's ceiling: the budget covers the whole result in UTF-8 bytes (`transcript.rs`), 5 000 under `ok()`'s 60 000-byte cap
/// (`result.rs`).
const MAX_TRANSCRIPT_CHARS: i64 = 55_000;
const TRUNCATED_HINT: &str = "Shed to fit maxChars: reasoning, then tool detail, then the oldest rows (coveredTurns says which turns are left). Raise maxChars (max 55000), include less, or use get_turn_diff for one turn's file changes.";
/// get_session sheds subagent rows too when its detail would pass the cap (`views.rs`), so this promises no full roster.
const SUBAGENTS_TRIMMED_HINT: &str = "The subagent list was trimmed too; get_session may list more of it.";

/// The hint a read_transcript result carries, or none for a whole one that read every turn of its range: first `unavailable`, the
/// sentence about the turns it could not read whole ([`unavailable_hint`]), then the shed hint. That one keys on `truncated`, which
/// `transcript.rs` sets on every result it sheds, a trimmed subagent list alone included; `subagents_truncated` is present only when the
/// list was trimmed. A shed result stays `TRANSCRIPT_HINT_BYTES` under `max_chars` for this field, and the `unavailable` sentence's bytes
/// more, so the answer, hint included, keeps within `max_chars`.
fn transcript_hint(result: &TranscriptResult, unavailable: Option<&str>) -> Option<String> {
    let shed = result.truncated.then(|| {
        if result.subagents_truncated == Some(true) { format!("{TRUNCATED_HINT} {SUBAGENTS_TRIMMED_HINT}") } else { TRUNCATED_HINT.to_owned() }
    });
    match (json::non_empty(unavailable), shed) {
        (Some(unavailable), Some(shed)) => Some(format!("{unavailable} {shed}")),
        (unavailable, shed) => unavailable.map(str::to_owned).or(shed),
    }
}

/// Why a `beforeTurn` past the last turn is refused, naming the range that is not.
fn before_turn_refusal(turn_count: i64) -> String {
    if turn_count == 0 {
        return "This conversation has no started turn yet, so there is no turn to read before: leave beforeTurn out.".to_owned();
    }
    let valid = if turn_count == 1 { "2".to_owned() } else { format!("between 2 and {}", turn_count + 1) };
    format!("beforeTurn must be {valid}: this conversation has {turn_count} started turn{}.", if turn_count == 1 { "" } else { "s" })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptArgs {
    session_id: String,
    #[serde(with = "rt::serde_ext::int")]
    turns: i64,
    /// A whole number of any size: the schema sets no maximum.
    before_turn: Option<f64>,
    agent_id: Option<String>,
    include: Vec<TranscriptInclude>,
    #[serde(with = "rt::serde_ext::int")]
    max_chars: i64,
}

/// The transcript as read_transcript has always answered it (the pre-catalog tool, moved here from `messages.rs`), within `max_chars`.
async fn read_transcript_record(api: &dyn DaemonApi, args: &TranscriptArgs, max_chars: i64) -> Result<Map<String, Value>> {
    let session_id = &args.session_id;
    require_chat_session(api, session_id).await?;
    let snap = read_thread(api, session_id).await?;
    let turn_count = started_turns(&snap.turns).len() as i64;
    if args.before_turn.is_some_and(|before_turn| before_turn > (turn_count + 1) as f64) {
        return Err(ToolError::new("INVALID_ARGUMENT", before_turn_refusal(turn_count)).into());
    }
    let before_turn = args.before_turn.map(|before_turn| before_turn as i64);
    // Turns older than the window come from the host's thread index; a page it cannot read is reported, never thrown.
    let range = transcript_range(turn_count, args.turns, before_turn);
    let agent_id = args.agent_id.as_deref();
    let older = read_older_history(api, session_id, &snap, range, ReadOlderHistoryOptions { agent_id }).await;
    let read = &*older.snapshot;
    // "" names no subagent: refused like any unknown id, never read as "the main view" (the schema refuses it first). A subagent of an
    // older turn is known by the rows a page brought back.
    if let Some(agent_id) = agent_id
        && !read.roster.iter().any(|r| r.id == agent_id)
        && !read.items.iter().any(|i| i.agent_id() == Some(agent_id))
    {
        let known = read.roster.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ");
        let known = json::non_empty(Some(&known)).unwrap_or("none");
        return Err(ToolError::new("INVALID_ARGUMENT", format!("No subagent \"{agent_id}\". Known: {known}.")).into());
    }
    let unavailable = older.unavailable.as_ref().map(|unavailable| TranscriptUnavailable { turns: unavailable.turns, hint: unavailable_hint(unavailable, range.end) });
    let options = TranscriptOptions {
        turns: args.turns,
        before_turn,
        agent_id,
        include: &args.include,
        max_chars,
        unavailable: unavailable.as_ref(),
        window_items: Some(&snap.items),
    };
    let result = transcript_entries(read, options);
    let hint = transcript_hint(&result, unavailable.as_ref().map(|unavailable| unavailable.hint.as_str()));
    let mut record = object_of(&result);
    if let Some(hint) = hint {
        set(&mut record, "hint", hint);
    }
    Ok(record)
}

async fn run_read_transcript(args: TranscriptArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    if ctx.caller.is_external() {
        return read_transcript_record(api, &args, args.max_chars).await;
    }
    let tabs = session_among_tabs(api, &args.session_id).await?;
    let frame = chat_frame(&ctx.caller, &tabs.sessions, &tabs.summary);
    // The frame comes out of the caller's own budget, so the answer still keeps within maxChars.
    let record = read_transcript_record(api, &args, (args.max_chars - frame.bytes).max(2_000)).await?;
    Ok(framed(frame.before, record, frame.after))
}

fn read_transcript() -> AnyOrquesterTool {
    let spec = session_tool(
        "read_transcript",
        "Read the transcript",
        // A list cut to fit ends in one element of its own shape counting the rest (`transcript.rs` `cut_row`): a changedFiles "…N more
        // files" string, a files row {path: "…N more files", additions, deletions} with the rest's line totals, an attachments row {name:
        // "…N more attachments", type: "omitted"}. The description has to say so: it reads as data.
        "A session's turns, newest last: messages, tool calls, approvals, questions, plans, file changes, errors. A list cut to fit ends in a marker counting the rest (\"…12 more files\"), not an entry.",
        ToolsetId::Core,
        Tier::Read,
        READ_ONLY,
        z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            ("turns", z::number().int().min(1).max(200).default(3).describe("Turns to read: the latest, or those before beforeTurn.")),
            ("beforeTurn", z::number().int().min(2).optional().describe("Page back: the last result's olderTurns + 1.")),
            ("agentId", z::string().min(1).optional().describe("A subagent id (get_session): its own timeline.")),
            ("include", z::array(z::enum_(["reasoning", "tools", "activity"])).default(serde_json::json!(["tools", "activity"]))),
            (
                "maxChars",
                z::number().int().min(2_000).max(MAX_TRANSCRIPT_CHARS).default(40_000).describe("Result budget in bytes; over it rows are shed."),
            ),
        ]),
    );
    let scope = async |args: TranscriptArgs, ctx: ScopeContext| session_claim(&ctx, &args.session_id, reading(ScopeReads::Content)).await;
    define_tool(OrquesterTool::new(spec, scope, run_read_transcript).with_approval(async |args: TranscriptArgs, ctx| {
        let turns = match args.before_turn {
            Some(before_turn) => format!("{} before turn {}", args.turns, num::to_string(before_turn)),
            None => format!("the latest {}", args.turns),
        };
        session_card(&ctx, &args.session_id, "read the transcript of", vec![row("Turns", turns)], SessionCardMore::default()).await
    }))
}

// --- get_turn_diff ---

/// The room get_turn_diff's file list always has in the result, in JSON bytes, however big the diff: a turn that regenerated thousands
/// of files would otherwise leave the diff nothing, or push the result past the cap. A diff that leaves more unused (a 400-file rename
/// is almost all file list) gives the list that room instead.
const MIN_DIFF_FILES_BYTES: i64 = 20_000;

/// [`fit_files`]' answer.
struct FittedFiles<'a> {
    files: &'a [CheckpointFile],
    omitted: usize,
}

/// A checkpoint's changed files: the head whose JSON fits `budget` bytes, and how many were left out.
fn fit_files(files: &[CheckpointFile], budget: i64) -> FittedFiles<'_> {
    let mut kept = 0;
    let mut used = 2; // the brackets
    for file in files {
        let cost = result_bytes(file) + i64::from(kept > 0); // the separating comma
        if used + cost > budget {
            break;
        }
        used += cost;
        kept += 1;
    }
    FittedFiles { files: &files[..kept], omitted: files.len() - kept }
}

/// A turn's diff within `budget` bytes of result (the pre-catalog get_turn_diff's answer at the full cap).
async fn turn_diff(api: &dyn DaemonApi, session_id: &str, turn: Option<f64>, ignore_whitespace: bool, budget: i64) -> Result<Map<String, Value>> {
    require_chat_session(api, session_id).await?;
    let snap = read_thread(api, session_id).await?;
    // Checkpoints are keyed by turn ORDINAL and sparse (a non-git project captures nothing); default to the latest turn that has one.
    let latest_checkpointed = snap.checkpoints.iter().fold(0, |max, c| max.max(c.checkpoint_turn_count));
    let turn_count = turn.map_or(latest_checkpointed, |turn| turn as i64);
    if turn_count < 1 {
        return Err(ToolError::new("INVALID_ARGUMENT", "This session has no checkpointed turn yet.").into());
    }
    let query = [("ignoreWhitespace".to_owned(), if ignore_whitespace { "1" } else { "0" }.to_owned())].into();
    let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
    let res: TurnDiffResponse = expect_ok(api.request(DaemonMethod::Get, &agent_chat_routes::turn_diff(session_id, turn_count), opts).await?)?;
    let files = snap.checkpoints.iter().find(|c| c.checkpoint_turn_count == turn_count).map_or(&[][..], |c| &c.files);
    let answer = |files: &[CheckpointFile], omitted: Option<usize>, diff: &str, truncated: bool| {
        let mut answer = Map::new();
        set(&mut answer, "turn", res.to_turn_count);
        set(&mut answer, "fromTurn", res.from_turn_count);
        set(&mut answer, "files", files);
        if let Some(omitted) = omitted {
            set(&mut answer, "filesTruncated", true);
            set(&mut answer, "omittedFiles", omitted);
        }
        set(&mut answer, "diff", diff);
        set(&mut answer, "truncated", truncated);
        answer
    };
    // The list gets its floor, or all the diff leaves unused of the result beside the frame: the frame counted with the markers a cut
    // list would carry.
    let frame = result_bytes(&answer(&[], Some(files.len()), "", false));
    let listed = fit_files(files, MIN_DIFF_FILES_BYTES.max(budget - frame - json_bytes(&res.diff)));
    let omitted = (listed.omitted > 0).then_some(listed.omitted);
    // The diff gets whatever the rest of the result leaves of the result budget, so the whole result survives `ok()` intact instead of
    // being shed to a bare prefix.
    let diff = fit_json_bytes(&res.diff, budget - result_bytes(&answer(listed.files, omitted, "", false)));
    Ok(answer(listed.files, omitted, diff.text, diff.truncated))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnDiffArgs {
    session_id: String,
    /// A whole number of any size: the schema sets no maximum.
    turn: Option<f64>,
    ignore_whitespace: Option<bool>,
}

async fn run_get_turn_diff(args: TurnDiffArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let ignore_whitespace = args.ignore_whitespace == Some(true);
    if ctx.caller.is_external() {
        return turn_diff(api, &args.session_id, args.turn, ignore_whitespace, MAX_RESULT_BYTES).await;
    }
    let tabs = session_among_tabs(api, &args.session_id).await?;
    let frame = chat_frame(&ctx.caller, &tabs.sessions, &tabs.summary);
    let diff = turn_diff(api, &args.session_id, args.turn, ignore_whitespace, MAX_RESULT_BYTES - frame.bytes).await?;
    Ok(framed(frame.before, diff, frame.after))
}

fn get_turn_diff() -> AnyOrquesterTool {
    let spec = session_tool(
        "get_turn_diff",
        "Get a turn's diff",
        "Unified diff of the files a turn changed. Too large: cut at the end (truncated:true); a long file list too (filesTruncated, omittedFiles).",
        ToolsetId::ChatExtras,
        Tier::Read,
        READ_ONLY,
        z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            ("turn", z::number().int().min(1).optional().describe("1-based; default: the latest checkpointed turn.")),
            (
                "ignoreWhitespace",
                z::boolean().optional().describe("Hide whitespace-only changes. Default false: every change, indentation included."),
            ),
        ]),
    );
    let scope = async |args: TurnDiffArgs, ctx: ScopeContext| session_claim(&ctx, &args.session_id, reading(ScopeReads::Content)).await;
    define_tool(OrquesterTool::new(spec, scope, run_get_turn_diff).with_approval(async |args: TurnDiffArgs, ctx| {
        let turn = args.turn.map_or_else(|| "the latest checkpointed".to_owned(), num::to_string);
        session_card(&ctx, &args.session_id, "read a turn's file changes in", vec![row("Turn", turn)], SessionCardMore::default()).await
    }))
}

// --- update_session ---

const OWN_CHILDREN_UPDATE: &str = "update_session changes only this chat's own title, or the chats this chat created (create_session, fork_session).";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateArgs {
    session_id: String,
    title: Option<String>,
    model: Option<String>,
    options: Option<IndexMap<String, ProviderOptionSelectionValue>>,
    runtime_mode: Option<RuntimeMode>,
    account_id: Option<String>,
    force: bool,
}

/// Legacy models included: a thread whose model has since gone legacy can still change its options.
const WITH_LEGACY: LoadAgentsOptions = LoadAgentsOptions { include_legacy_models: true };

/// What a chat's account switch would newly give a box ([`exposed_box`]): the target's project box, or a temporary box it owns.
async fn switch_box_account(args: &UpdateArgs, ctx: &ScopeContext) -> Result<Option<BoxAccountExposure>> {
    let api = &*ctx.api;
    let Some(boxes_of_chat) = api.optional().boxes_of_chat.filter(|_| !ctx.caller.is_external() && args.account_id.is_some()) else { return Ok(None) };
    let summary = require_chat_session(api, &args.session_id).await?;
    let target = DaemonChatBoxTarget { project_path: summary.project_path, thread_id: Some(summary.id) };
    if boxes_of_chat(&target).is_empty() {
        return Ok(None);
    }
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, &summary.ref_id)?;
    let account_id = validate_account_id(agent, args.account_id.as_deref())?;
    let (Some(r#box), Some(account_id)) = (exposed_box(api, &target, account_id.as_deref()), account_id) else { return Ok(None) };
    let label = agent.accounts.iter().find(|account| account.id == account_id).map_or_else(|| account_id.clone(), |account| account.label.clone());
    Ok(Some(BoxAccountExposure { r#box, account_id, label, agent: agent.id.clone() }))
}

async fn scope_update_session(args: UpdateArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if let Some(caller) = ctx.caller.thread() {
        let settings = args.model.is_some() || args.options.is_some() || args.runtime_mode.is_some() || args.account_id.is_some();
        if args.session_id == caller.thread_id && settings {
            let message = "A chat may change only its own title; ask the user to change its model, options, permission mode or account.";
            return Err(ToolError::new("PERMISSION_DENIED", message).into());
        }
        // Never broader (§4.1): a chat it created may run in the caller's mode or a narrower one. A caller mode the catalogue does not know
        // allows none (fail closed: `runtime_modes_up_to` is empty for it).
        let allowed = runtime_modes_up_to(caller.runtime_mode.as_str());
        if let Some(mode) = args.runtime_mode.filter(|mode| !allowed.contains(mode)) {
            let allowed = allowed.into_iter().map(RuntimeMode::as_str).collect::<Vec<_>>().join(", ");
            let allowed = json::non_empty(Some(&allowed)).unwrap_or("none");
            let message = format!("runtimeMode {mode} is broader than this chat's {}; allowed: {allowed}.", caller.runtime_mode);
            return Err(ToolError::new("PERMISSION_DENIED", message).into());
        }
    }
    let claim =
        ScopeClaim { writes: true, self_: Some(ScopeSelf::TitleOnly), own_children_only: Some(OWN_CHILDREN_UPDATE.to_owned()), ..Default::default() };
    let claim = session_claim(&ctx, &args.session_id, claim).await?;
    Ok(match switch_box_account(&args, &ctx).await? {
        Some(_) => ScopeClaim { resolved: Some(ACCOUNT_SPEND), ..claim },
        None => claim,
    })
}

async fn approve_update_session(args: UpdateArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let mut rows = Vec::new();
    if let Some(title) = &args.title {
        rows.push(row("Title", title));
    }
    if let Some(model) = &args.model {
        rows.push(row("Model", model));
    }
    if let Some(options) = &args.options {
        rows.push(row("Options", json::stringify(options)));
    }
    if let Some(mode) = args.runtime_mode {
        rows.push(row("Permission mode", mode.as_str()));
    }
    if let Some(account_id) = &args.account_id {
        rows.push(row("Account", account_id));
    }
    if args.force {
        rows.push(row("Force", "yes — cuts a running turn"));
    }
    let base = session_card(&ctx, &args.session_id, "change the settings of", rows, SessionCardMore::default()).await?;
    let exposure = switch_box_account(&args, &ctx).await?;
    Ok(match (exposure, ctx.caller.thread()) {
        (Some(exposure), Some(caller)) => box_account_card(base, &exposure, caller),
        _ => base,
    })
}

/// What update_session changes, every check done.
struct Changes {
    title: Option<String>,
    /// The one /mode body: model, options and permission mode (atomic on the host).
    mode: Map<String, Value>,
    /// The fields `mode` changes, as the result names them.
    mode_fields: Vec<&'static str>,
    account_id: Option<String>,
}

/// Writes in order; `applied` records only what landed.
async fn apply_changes(api: &dyn DaemonApi, session_id: &str, changes: Changes, applied: &mut Vec<&'static str>) -> Result<()> {
    if let Some(title) = changes.title {
        let mut body = Map::new();
        set(&mut body, "title", title);
        let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
        expect_ok::<Value>(api.request(DaemonMethod::Put, &format!("/api/sessions/{}", uri::encode_uri_component(session_id)), opts).await?)?;
        applied.push("title");
    }
    if !changes.mode_fields.is_empty() {
        send_command(api, session_id, AgentChatCommandName::Mode, changes.mode, SendCommandOptions::default()).await?;
        applied.extend(changes.mode_fields);
    }
    if let Some(account_id) = changes.account_id {
        let mut body = Map::new();
        set(&mut body, "accountId", account_id);
        send_command(api, session_id, SendCommandName::Account, body, SendCommandOptions::default()).await?;
        applied.push("accountId");
    }
    Ok(())
}

async fn run_update_session(args: UpdateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let summary = require_chat_session(api, &args.session_id).await?;
    let snap = read_thread_head(api, &args.session_id, &ThreadHeadQuery::default()).await?;
    let state = ThreadState::from(&snap);
    let current = &snap.head.model_selection;
    let wants_selection = args.model.is_some() || args.options.is_some();
    // Decided on the registry id first, then the thread's adapter: the GUI's `chatAccountSwitchSupported`.
    if args.account_id.is_some() && (summary.ref_id == "opencode" || snap.head.adapter.as_str() == "opencode") {
        let message = "OpenCode runs one server per project under the daemon's own identity; it has no per-session account.";
        return Err(ToolError::new("INVALID_ARGUMENT", message).into());
    }
    // The catalogue only when something is checked against it, so a rename or a permission change never depends on it.
    let mut selection = None;
    let mut account_id = None;
    if wants_selection || args.account_id.is_some() {
        let agents = load_agents(api, WITH_LEGACY).await?;
        let agent = find_agent(&agents, &summary.ref_id)?;
        if wants_selection {
            let input = ModelSelectionInput { model: args.model.as_deref(), options: args.options.as_ref(), current: Some(current) };
            selection = Some(resolve_model_selection(agent, input)?);
        }
        account_id = validate_account_id(agent, args.account_id.as_deref())?;
    }
    // What would actually change.
    let mut mode = Map::new();
    let mut mode_fields: Vec<&'static str> = Vec::new();
    if let Some(selection) = selection.filter(|selection| !same_selection(selection, current)) {
        if selection.model != current.model {
            mode_fields.push("model");
        }
        if args.options.is_some() || mode_fields.is_empty() {
            mode_fields.push("options");
        }
        // `instanceId` routes the provider instance, not the model: carried unchanged, as the composer does.
        let changed = ModelSelection { instance_id: current.instance_id.clone(), model: selection.model, options: Some(selection.options), origin: rt::Origin::new() };
        set(&mut mode, "modelSelection", changed);
    }
    if let Some(runtime_mode) = args.runtime_mode.filter(|mode| *mode != snap.head.runtime_mode) {
        set(&mut mode, "runtimeMode", runtime_mode);
        mode_fields.push("runtimeMode");
    }
    // Only a real change restarts the agent, so only a real change is refused mid-turn: a field that already holds its value is skipped
    // below and cuts nothing.
    if !mode_fields.is_empty() && is_turn_active(&summary, state) && !args.force {
        // Under a continuing goal the next turn starts as this one ends (goals §4.7): waiting never helps, and a `/goal pause` alone lets
        // this turn run to its end: an interrupt pauses the goal and stops the turn. A goal an Orquester update holds (§5.7) starts no
        // next turn here: waiting does help.
        let message = if goal_continuing(&summary, state) && !goal_held_for_update(&summary, state) {
            "A goal turn is running, and the goal starts the next one by itself; changing the model or permission mode restarts the agent and would cut it. control_session {action: \"interrupt\"} pauses the goal and stops the turn — or pass force:true."
        } else {
            "A turn is running; changing the model or permission mode restarts the agent and would cut it. Wait, control_session {action: \"interrupt\"}, or pass force:true."
        };
        return Err(ToolError::new("SESSION_BUSY", message).into());
    }
    // The tab record spells the system identity as an absent id; the wire spells it "system".
    let on_account = json::non_empty(summary.account_id.as_deref()).unwrap_or(SYSTEM_ACCOUNT_ID);
    let account_id = account_id.filter(|account_id| account_id != on_account);
    if let Some(account_id) = &account_id {
        if let Some(refusal) = switch_refusal(&summary, state) {
            return Err(ToolError::new("SESSION_BUSY", refusal).into());
        }
        if !ctx.caller.is_external() {
            let target = DaemonChatBoxTarget { project_path: summary.project_path.clone(), thread_id: Some(summary.id.clone()) };
            require_box_account_card(&ctx, &target, Some(account_id), "update_session")?;
        }
    }
    // Every check has run. `applied` rides a mid-way failure's detail.
    let mut applied = Vec::new();
    let title = args.title.filter(|title| *title != summary.title);
    if let Err(error) = apply_changes(api, &args.session_id, Changes { title, mode, mode_fields, account_id }, &mut applied).await {
        let Some(ToolError { code, message, detail }) = error.downcast_ref::<ToolError>().cloned() else { return Err(error) };
        let mut landed = Map::new();
        set(&mut landed, "applied", applied);
        if let Some(cause) = detail {
            set(&mut landed, "cause", cause);
        }
        return Err(ToolError::with_detail(code, message, landed).into());
    }
    let session = chat_detail(api, &args.session_id).await?;
    // The detail carries the target's words (its last reply, plan, requests): another chat's are marked as data (§4.3).
    let mut result = chat_notice(&ctx.caller, &args.session_id);
    set(&mut result, "applied", applied);
    set(&mut result, "session", &session);
    if !ctx.caller.is_external() {
        let sessions = list_sessions(api, None).await?;
        let target = SessionSummary { title: session.title, ..summary };
        spread(&mut result, chat_thread_ref(&ctx.caller, &sessions, &target, None));
    }
    Ok(result)
}

fn update_session() -> AnyOrquesterTool {
    let spec = session_tool(
        "update_session",
        "Update session settings",
        "Change a chat's model, options, permission mode, account and/or title. Model/mode changes restart a live agent; refused mid-turn unless force. Account switch: idle session only; applies on the next message.",
        ToolsetId::ChatExtras,
        Tier::Act,
        MUTATING_IDEMPOTENT,
        z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            ("title", z::string().min(1).max(300).optional()),
            // min(1): an empty model would read as the session's current one, a silent no-op.
            ("model", z::string().min(1).optional().describe("From list_agents.")),
            ("options", OPTIONS_SCHEMA.optional()),
            ("runtimeMode", RUNTIME_MODE_SCHEMA.optional()),
            ("accountId", z::string().optional().describe("From list_agents, or \"system\".")),
            ("force", z::boolean().default(false).describe("Apply mid-turn, cutting the turn.")),
        ]),
    );
    define_tool(
        OrquesterTool::new(spec, scope_update_session, run_update_session)
            .with_chat_note("Only chats you created (incl. forks); never a broader mode than yours. This chat: title only.")
            // Only a chat's switch that gives a box a new account spends (looked up by `scope`).
            .with_spend_family(PerCall::by(|_: &UpdateArgs, scope| scope.resolved?.spend_family))
            .with_approval(approve_update_session),
    )
}

// --- control_session ---

/// How long a rewind waits for the host to finish the rewind it accepted.
const REWIND_WAIT_MS: i64 = 10_000;
/// How long that wait goes without reading the thread again when no bus event about the session wakes it first: a rewind's failure row
/// moves nothing on the session's summary, so no event may ever announce it.
const REWIND_RECHECK_MS: i64 = 1_000;
/// What §5.5 step 6 appends, as an `error` activity, for any rewind that failed (`orchestrator.rs` `revert_effect`).
const REVERT_FAILED_ACTIVITY_KIND: &str = "checkpoint.revert.failed";

/// A failed rewind's row.
fn revert_failure(item: &ThreadItem) -> Option<&ThreadActivityItem> {
    item.as_activity().map(AsRef::as_ref).filter(|item| item.activity_kind == REVERT_FAILED_ACTIVITY_KIND)
}

/// Where a turn begins among the thread's rows: its user message, else its first row; `None` when none is left.
fn turn_opening(items: &[ThreadItem], turn: &StartedTurn<'_>) -> Option<usize> {
    let by_message = turn.user_message_id.as_ref().and_then(|id| items.iter().position(|item| item.id() == id));
    by_message.or_else(|| items.iter().position(|item| item.turn_id() == Some(turn.turn_id)))
}

/// The fewest turns a rewind may keep. The provider holds nothing from before the thread's LAST settled compaction, so the GUI withholds
/// "rewind to here" on every message before it (rows.logic.ts `buildRevertTurnCountByUserMessageId`, and a history page's `rewindable`),
/// and the adapter would refuse the rollback. Which row is that marker is the rule in the API's `compaction.rs`, which this tool and the
/// thread index call as [`is_settled_conversation_compaction`] and the GUI's window gate composes from the same parts over its parent
/// timeline: a `context-compaction` row or the legacy `thread.state.changed {state: "compacted"}`, settled (an unreadable state is), and
/// not a subagent's own (a non-blank `agentId` on the row or on its payload). Turns are in start order, so the first one that begins
/// after the marker is the earliest a rewind may cut at. 0 when nothing was compacted; the started-turn count when no turn began after
/// it.
///
/// "Before" and "after" are positions in `snap.items`, the fold's append order, where the GUI sorts its timeline by `createdAt`
/// (entries.logic.ts). For a real log the two agree: the fold appends each row when its event lands in the host's append-only log, and
/// the host stamps the row then; a row updated later keeps both its place and its stamp. A turn with no row left in the window is placed
/// by its own start instead: retention evicts rows but never a turn record and never the marker, so on a long thread an early marker
/// outlives the rows of every turn between it and the window: turns the host rewinds to, and the GUI offers from its history pages.
fn fewest_kept_turns(snap: &ThreadSnapshotPayload) -> usize {
    let Some(marker) = snap.items.iter().rposition(is_settled_conversation_compaction) else { return 0 };
    let marked_at = snap.items[marker].created_at();
    let started = started_turns(&snap.turns);
    let after = |turn: &StartedTurn<'_>| match turn_opening(&snap.items, turn) {
        Some(opening) => opening > marker,
        None => str16::compare(turn.started_at.as_deref().unwrap_or(&turn.requested_at), marked_at).is_gt(),
    };
    started.iter().position(after).unwrap_or(started.len())
}

/// send_message's refusal (`messages.rs` `ready_to_send`), worded for a rewind: the agent is waiting on the caller.
fn pending_refusal(snap: &ThreadSnapshotPayload) -> Option<ToolError> {
    let PendingRequests { approvals, user_inputs, .. } = &snap.pending;
    if approvals.is_empty() && user_inputs.is_empty() {
        return None;
    }
    let approval = approvals.iter().map(|a| format!("approval {} (respond_to_request with decision)", a.request_id));
    let question = user_inputs
        .iter()
        .map(|q| format!("question {} (respond_to_request with answers{})", q.request_id, if q.dismissible { " or dismiss" } else { "" }));
    let open = approval.chain(question).collect::<Vec<_>>().join(" and ");
    let mut detail = Map::new();
    set(&mut detail, "approvals", approvals.iter().map(|a| &a.request_id).collect::<Vec<_>>());
    set(&mut detail, "questions", user_inputs.iter().map(|q| &q.request_id).collect::<Vec<_>>());
    let message = format!("Resolve the agent's open request before rewinding: it is waiting on {open}. get_session shows the details.");
    Some(ToolError::with_detail("PENDING_REQUEST", message, detail))
}

/// A rewind's failure row as the tool's answer: its summary and the host's reason (`payload.detail`), as the GUI shows them.
fn rewind_failed(row: &ThreadActivityItem, seq: i64) -> ToolError {
    let reason = str16::trim(json::get_str(&row.payload, &["detail"]).unwrap_or_default());
    let summary = json::non_empty(Some(str16::trim(&row.summary))).unwrap_or("Rewind failed");
    let mut detail = Map::new();
    set(&mut detail, "seq", seq);
    set(&mut detail, "activityId", &row.id);
    if reason.is_empty() {
        return ToolError::with_detail("COMMAND_REJECTED", format!("{summary}."), detail);
    }
    set(&mut detail, "reason", reason);
    ToolError::with_detail("COMMAND_REJECTED", format!("{summary}: {reason}"), detail)
}

/// `{ seq }`.
fn seq_detail(seq: i64) -> Map<String, Value> {
    Map::from_iter([("seq".to_owned(), seq.into())])
}

/// The rewind [`await_rewind`] waits on.
struct RewindTarget<'a> {
    keep_turns: usize,
    first_dropped_turn_id: &'a str,
    seq: i64,
}

/// Until `wake` settles, `ms` (cut to whole milliseconds, as Node's timers do) passes, or `signal` aborts from now on. Its timer and its
/// abort listener end with it.
async fn pause(ms: f64, signal: &rt::abort::AbortSignal, wake: Deferred<()>) {
    struct End<'a>(&'a rt::abort::AbortSignal, u64, Timer);
    impl Drop for End<'_> {
        fn drop(&mut self) {
            self.2.clear();
            self.0.off(self.1);
        }
    }
    let (timed, aborted) = (wake.clone(), wake.clone());
    let timer = set_timeout(ms as i64, move || {
        timed.resolve(());
    });
    let listener = signal.on_abort(move |_| {
        aborted.resolve(());
    });
    let _end = End(signal, listener, timer);
    wake.promise().await
}

/// What the bus said about the session while [`await_rewind`] waits.
#[derive(Default)]
struct Heard {
    events: Cell<u64>,
    closed: Cell<bool>,
    wake: RefCell<Option<Deferred<()>>>,
}

/// Ends the subscription with the wait, however it ends.
struct Off(Subscription);
impl Drop for Off {
    fn drop(&mut self) {
        self.0.off();
    }
}

/// The host answers `/revert` with `{seq}` long before the rollback runs: that is an effect (`orchestrator.rs` `revert_effect`), and an
/// adapter's refusal leaves only a `checkpoint.revert.failed` row. So, as the GUI does (`waitForRewind`), the outcome is read off the
/// thread: the rewind landed once at most `keep_turns` turns are started, or the first dropped one is gone (a turn sent right after the
/// rewind cannot hide it); it failed on a failure row that was not there before the POST. The thread is read again on every bus event
/// about the session, else every [`REWIND_RECHECK_MS`] (never a fixed sleep) until [`REWIND_WAIT_MS`]; a closed request ends the wait at
/// once. The bus listener, the timer and the abort listener are always removed.
async fn await_rewind(ctx: &CallContext, session_id: &str, target: RewindTarget<'_>, known_failures: &HashSet<String>) -> Result<()> {
    let RewindTarget { keep_turns, first_dropped_turn_id, seq } = target;
    // Elapsed time as wait.rs counts it: the larger of the caller's clock and the monotonic one.
    let started_at = ctx.now();
    let started_mono = monotonic_ms();
    let remaining = || REWIND_WAIT_MS as f64 - ((ctx.now() - started_at) as f64).max(monotonic_ms() - started_mono);
    // A retry would take a late failure row of THIS rewind for its own (the row names no command), and get_session shows no failure: so
    // the text says how to tell the outcome instead.
    let in_progress = || {
        let message = format!(
            "The rewind is still in progress — do not rewind again. It has landed once get_session's chat.turnCount comes down to keepTurns ({keep_turns}); if it failed, read_transcript shows a \"Rewind failed\" error."
        );
        ToolError::with_detail("SESSION_BUSY", message, seq_detail(seq))
    };
    let heard = Rc::new(Heard::default());
    let (listener, id) = (heard.clone(), session_id.to_owned());
    let _off = Off(ctx.api.subscribe(Rc::new(move |event| {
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
    loop {
        if heard.closed.get() {
            let message = format!("Session \"{session_id}\" was closed while rewinding.");
            return Err(ToolError::with_detail("SESSION_NOT_FOUND", message, seq_detail(seq)).into());
        }
        if ctx.signal.aborted() {
            return Err(in_progress().into());
        }
        let seen = heard.events.get();
        let snap = read_thread(&*ctx.api, session_id).await?;
        let started = started_turns(&snap.turns);
        if started.len() <= keep_turns || !started.iter().any(|turn| turn.turn_id == first_dropped_turn_id) {
            return Ok(());
        }
        if let Some(failure) = snap.items.iter().filter_map(revert_failure).find(|item| !known_failures.contains(&item.id)) {
            return Err(rewind_failed(failure, seq).into());
        }
        let left = remaining();
        if left <= 0.0 || ctx.signal.aborted() {
            return Err(in_progress().into());
        }
        // Nothing about the session moved during that read: wait until something does, or look again shortly.
        if heard.events.get() == seen {
            let wake = Deferred::new();
            heard.wake.replace(Some(wake.clone()));
            pause(left.min(REWIND_RECHECK_MS as f64), &ctx.signal, wake).await;
            heard.wake.replace(None);
        }
    }
}

/// `{ seq, session }`: a command's answer, the session read after it.
async fn commanded(api: &dyn DaemonApi, session_id: &str, seq: i64) -> Result<Map<String, Value>> {
    let session = chat_detail(api, session_id).await?;
    let mut result = seq_detail(seq);
    set(&mut result, "session", session);
    Ok(result)
}

/// The GUI's "Rewind to here" (the pre-catalog revert_session).
async fn rewind(ctx: &CallContext, session_id: &str, keep_turns: f64) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let invalid = |message: String| Err(ToolError::new("INVALID_ARGUMENT", message).into());
    let summary = require_chat_session(api, session_id).await?;
    let snap = read_thread(api, session_id).await?;
    let agents = load_agents(api, LoadAgentsOptions::default()).await?;
    if !find_agent(&agents, &summary.ref_id)?.supports.rollback {
        return invalid(format!("{} does not support conversation rollback.", summary.ref_id));
    }
    let started = started_turns(&snap.turns); // turns are counted by START ORDER (turns.rs), never by checkpoints
    let count = started.len();
    if count == 0 {
        return invalid("This conversation has no turns to rewind.".to_owned());
    }
    // A whole number of any size: the schema sets no maximum.
    let Some(first_dropped) = started.get(keep_turns as usize) else {
        let plural = if count == 1 { "" } else { "s" };
        return invalid(format!("keepTurns must be between 0 and {}: this conversation has {count} started turn{plural}.", count - 1));
    };
    let keep_turns = keep_turns as usize;
    let fewest = fewest_kept_turns(&snap);
    if keep_turns < fewest {
        let why = "Cannot rewind past the last context compaction — the agent no longer holds what came before it";
        return invalid(if fewest < count {
            format!("{why}. keepTurns must be between {fewest} and {}.", count - 1)
        } else {
            format!("{why}, and it happened in the latest turn: there is no turn to rewind to.")
        });
    }
    if is_turn_active(&summary, &snap) {
        return Err(ToolError::new("SESSION_BUSY", "Stop the current turn before rewinding.").into());
    }
    if let Some(pending) = pending_refusal(&snap) {
        return Err(pending.into());
    }
    // Only a failure row that appears after the POST answers this rewind.
    let known_failures: HashSet<String> = snap.items.iter().filter_map(revert_failure).map(|item| item.id.clone()).collect();
    let mut body = Map::new();
    set(&mut body, "targetTurnCount", keep_turns);
    let seq = send_command(api, session_id, AgentChatCommandName::Revert, body, SendCommandOptions::default()).await?.seq;
    let landed = async {
        await_rewind(ctx, session_id, RewindTarget { keep_turns, first_dropped_turn_id: first_dropped.turn_id, seq }, &known_failures).await?;
        commanded(api, session_id, seq).await
    };
    landed.await.map_err(|error| {
        // The host accepted the command: whatever fails after it (a thread read in the wait, the detail read after it) keeps its code and
        // safe message (a thrown one is logged, never echoed) and gains the command's seq.
        let failure = to_safe_tool_error(&error).structured_content;
        let mut detail = detail_fields(failure.detail);
        set(&mut detail, "seq", seq);
        ToolError::with_detail(failure.code, failure.message, detail).into()
    })
}

rt::string_enum! {
    /// control_session's `action`.
    enum ControlAction {
        Interrupt = "interrupt",
        StopTask = "stop_task",
        StopProcess = "stop_process",
        Compact = "compact",
        Rewind = "rewind",
        Close = "close",
    }
}

impl ControlAction {
    /// Spec §4.1: acts only on the caller's own children (lineage parent + `agent_created`, §13 c).
    const fn own_child_only(self) -> bool {
        matches!(self, Self::StopProcess | Self::Compact | Self::Rewind | Self::Close)
    }

    /// Changes the conversation or the tab (refused while planning); interrupt and stops only stop work.
    const fn changes_data(self) -> bool {
        matches!(self, Self::Compact | Self::Rewind | Self::Close)
    }

    /// The action as a card says it: "wants to … the chat".
    const fn verb(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::StopTask => "stop a background task of",
            Self::StopProcess => "stop the agent process of",
            Self::Compact => "compact the context of",
            Self::Rewind => "rewind",
            Self::Close => "close",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlArgs {
    session_id: String,
    action: ControlAction,
    task_id: Option<String>,
    /// A whole number of any size: the schema sets no maximum.
    keep_turns: Option<f64>,
}

/// `taskId` belongs to stop_task, `keepTurns` to rewind, and each needs its own.
fn check_control_args(args: &ControlArgs) -> Result<()> {
    let problem = if args.action == ControlAction::StopTask && args.task_id.is_none() {
        "stop_task needs taskId (a subagents[].id from get_session)."
    } else if args.action == ControlAction::Rewind && args.keep_turns.is_none() {
        "rewind needs keepTurns."
    } else if args.task_id.is_some() && args.action != ControlAction::StopTask {
        "taskId is for action stop_task only."
    } else if args.keep_turns.is_some() && args.action != ControlAction::Rewind {
        "keepTurns is for action rewind only."
    } else {
        return Ok(());
    };
    Err(ToolError::new("INVALID_ARGUMENT", problem).into())
}

async fn scope_control_session(args: ControlArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    check_control_args(&args)?;
    let action = args.action;
    let claim = ScopeClaim {
        writes: action.changes_data(),
        self_: Some(ScopeSelf::Refuse),
        own_children_only: action
            .own_child_only()
            .then(|| format!("control_session {action} acts only on chats this chat created (create_session, fork_session).")),
        ..Default::default()
    };
    session_claim(&ctx, &args.session_id, claim).await
}

async fn approve_control_session(args: ControlArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let mut rows = Vec::new();
    if let Some(task_id) = &args.task_id {
        rows.push(row("Task", task_id));
    }
    if let Some(keep_turns) = args.keep_turns {
        rows.push(row("Turns kept", num::to_string(keep_turns)));
    }
    session_card(&ctx, &args.session_id, args.action.verb(), rows, SessionCardMore::default()).await
}

async fn run_control_session(args: ControlArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    check_control_args(&args)?;
    // The link is read before acting: a closed tab is gone after.
    let target = if ctx.caller.is_external() { None } else { Some(session_among_tabs(&*ctx.api, &args.session_id).await?) };
    let result = control(&ctx, &args).await?;
    let Some(target) = target else { return Ok(result) };
    // A detail carries the target's words (its last reply, plan, requests): marked as another chat's data (§4.3).
    let notice = if result.contains_key("session") { chat_notice(&ctx.caller, &args.session_id) } else { Map::new() };
    Ok(framed(notice, result, chat_thread_ref(&ctx.caller, &target.sessions, &target.summary, None)))
}

async fn control(ctx: &CallContext, args: &ControlArgs) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let session_id = args.session_id.as_str();
    let mut body = Map::new();
    let command = match args.action {
        ControlAction::Interrupt => {
            require_chat_session(api, session_id).await?;
            let head = read_thread_head(api, session_id, &ThreadHeadQuery::default()).await?.head;
            // Name the turn only while the session runs one, read from the same head as the turn id.
            let turn_id = head.session.active_turn_id.filter(|_| head.session.status == ThreadSessionStatus::Running);
            if let Some(turn_id) = json::non_empty(turn_id.as_deref()) {
                set(&mut body, "turnId", turn_id);
            }
            AgentChatCommandName::Interrupt
        }
        ControlAction::StopTask => {
            require_chat_session(api, session_id).await?;
            set(&mut body, "taskId", &args.task_id);
            AgentChatCommandName::TaskStop
        }
        ControlAction::StopProcess => {
            require_chat_session(api, session_id).await?;
            AgentChatCommandName::SessionStop
        }
        ControlAction::Compact => {
            require_chat_session(api, session_id).await?;
            AgentChatCommandName::Compact
        }
        ControlAction::Rewind => return rewind(ctx, session_id, args.keep_turns.unwrap_or_default()).await,
        ControlAction::Close => {
            find_session(api, session_id).await?;
            let path = format!("/api/sessions/{}", uri::encode_uri_component(session_id));
            expect_ok::<Value>(api.request(DaemonMethod::Delete, &path, DaemonRequestOptions::default()).await?)?;
            let mut closed = Map::new();
            set(&mut closed, "closed", true);
            set(&mut closed, "sessionId", session_id);
            return Ok(closed);
        }
    };
    let seq = send_command(api, session_id, command, body, SendCommandOptions::default()).await?.seq;
    commanded(api, session_id, seq).await
}

fn control_session() -> AnyOrquesterTool {
    let spec = session_tool(
        "control_session",
        "Control a session",
        "interrupt: stop the turn (none running: background work; pauses a goal). stop_task: one background task (taskId: get_session subagents[].id). \
         stop_process: stop the agent, keep the tab. compact: the context. rewind: keep the first keepTurns turns (conversation only). close: the tab.",
        ToolsetId::Core,
        Tier::Act,
        // close and rewind discard, and an interrupt retried goes on to stop background work: the most dangerous action names the hints.
        ToolAnnotations { idempotent_hint: Some(false), ..DESTRUCTIVE },
        z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            ("action", z::enum_(ControlAction::ALL.iter().map(|action| action.as_str()))),
            ("taskId", z::string().min(1).optional()),
            ("keepTurns", z::number().int().min(0).optional()),
        ]),
    );
    define_tool(
        OrquesterTool::new(spec, scope_control_session, run_control_session)
            .with_chat_note("Not this chat. Beyond interrupt/stop_task: only chats you created.")
            .with_approval(approve_control_session),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> =
        Rc::from([list_sessions_tool(), get_session(), read_transcript(), get_turn_diff(), update_session(), control_session()]);
}

/// This family in the catalog (`catalog/mod.rs`), in catalog order: every call returns the same tools.
pub fn sessions_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "sessions_test.rs"]
mod sessions_test;
