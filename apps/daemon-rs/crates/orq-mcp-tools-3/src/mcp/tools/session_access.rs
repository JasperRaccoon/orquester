//! Port of apps/daemon/src/mcp/tools/session-access.ts
//!
//! The session-addressed families' shared helpers (unified MCP design 2026-10-15 §4.3, §5.1, §5.2, §7.1, §13 a): the scope claim of
//! a call naming one session, content rights, the chat result frame (`notice`, `threadRef`), the boundary cards of a session- or
//! project-addressed call, and the Attention Center order. A module of its own, below every family that uses it (`sessions.rs`,
//! `output.rs`, `requests.rs`, `search.rs`, `messages.rs`, `lineage.rs`, `watch.rs`), so none of them imports another for these.
use super::{row, set};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ApprovalPreviewSection, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalPreviewFieldRow, RUNTIME_MODES, RuntimeMode, THREAD_TOOL_REFERENCE_KEY, ThreadLineageRelation, ThreadToolRelation, UNTRUSTED_NOTICE,
    thread_tool_reference,
};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text, result_bytes};
use orq_mcp_2::mcp::addressing::{CanonicalProject, canonical_project, resolve_project};
use orq_mcp_4::mcp::reads::{find_session, list_sessions};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, ScopeClaim, ScopeContext, ThreadCaller, ToolCaller};
use rt::json::{Map, Value};
use rt::{Result, date, re, str16};
use std::cmp::Ordering;

// --- The caller ---

/// The calling chat, or `None` for an external caller.
pub fn thread_caller(caller: &ToolCaller) -> Option<&ThreadCaller> {
    caller.thread()
}

/// The caller as a card's title names it ("An agent" for an external caller).
pub fn agent_label(caller: &ToolCaller) -> String {
    let Some(caller) = caller.thread() else { return "An agent".to_owned() };
    match caller.agent_id {
        AgentAdapterId::Claude => "Claude",
        AgentAdapterId::Codex => "Codex",
        AgentAdapterId::Grok => "Grok",
        AgentAdapterId::Opencode => "OpenCode",
        other => other.as_str(),
    }
    .to_owned()
}

// --- Content rights and the scope claim (§5.1, §5.2, §13 a) ---

/// A permission mode's breadth; an unknown one is the narrowest (fail closed).
fn breadth(mode: RuntimeMode) -> Option<usize> {
    RUNTIME_MODES.iter().position(|known| *known == mode)
}

/// Whether a chat caller may read the CONTENT of a target project without a card (§5.2, §13 a): its own project always; another
/// project of its workspace from `auto`; any other project (and every project when the caller has none) only in `full-access`. A
/// target in no project never is. The caller itself (`is_self`, false by default in TS) always is.
pub fn has_content_rights(caller: &ThreadCaller, project: Option<&CanonicalProject>, is_self: bool) -> bool {
    if is_self {
        return true;
    }
    let Some(project) = project else { return false };
    if !caller.project_path.is_empty() && project.canonical == caller.project_path {
        return true;
    }
    let same_workspace = !caller.project_path.is_empty() && !caller.workspace.is_empty() && project.workspace == caller.workspace;
    breadth(caller.runtime_mode) >= breadth(if same_workspace { RuntimeMode::Auto } else { RuntimeMode::FullAccess })
}

/// Each distinct `project_path` of `sessions`, canonical (`None`: no project).
pub async fn canonical_projects(api: &dyn DaemonApi, sessions: &[SessionSummary]) -> IndexMap<String, Option<CanonicalProject>> {
    let mut out = IndexMap::new();
    for session in sessions {
        if !out.contains_key(&session.project_path) {
            out.insert(session.project_path.clone(), canonical_project(api, &session.project_path).await);
        }
    }
    out
}

/// What [`session_among_tabs`] found.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionAmongTabs {
    /// The session asked for.
    pub summary: SessionSummary,
    /// Every tab now, that one included.
    pub sessions: Vec<SessionSummary>,
}

/// The tabs now, and the one `session_id` names (`SESSION_NOT_FOUND` otherwise, as `find_session`).
pub async fn session_among_tabs(api: &dyn DaemonApi, session_id: &str) -> Result<SessionAmongTabs> {
    let sessions = list_sessions(api, None).await?;
    match sessions.iter().find(|s| s.id == session_id).cloned() {
        Some(summary) => Ok(SessionAmongTabs { summary, sessions }),
        None => Err(ToolError::new("SESSION_NOT_FOUND", format!("No session with id \"{}\". Use list_sessions.", clip_text(session_id, MAX_ECHO_CHARS))).into()),
    }
}

/// The scope claim of a call naming one session (§5.1): the session and, for a chat caller, its canonical project, which the gate
/// classifies (the caller itself is its own project: no project claimed). A session in no project is refused to chat callers (it
/// lies in no project they could be allowed into). External callers claim the session only: they are full trust, and the tool
/// validates the address itself. `claim` is the rest of the claim (`ScopeClaim { reads, writes, …, ..Default::default() }`): its
/// `projects` and `sessions` are this function's to set, whatever it holds.
pub async fn session_claim(ctx: &ScopeContext, session_id: &str, claim: ScopeClaim) -> Result<ScopeClaim> {
    let base = ScopeClaim { projects: vec![], sessions: vec![session_id.to_owned()], ..claim };
    if thread_caller(&ctx.caller).is_none_or(|caller| caller.thread_id == session_id) {
        return Ok(base);
    }
    let summary = find_session(&*ctx.api, session_id).await?;
    let Some(project) = canonical_project(&*ctx.api, &summary.project_path).await else {
        let id = clip_text(session_id, MAX_ECHO_CHARS);
        return Err(ToolError::new("PERMISSION_DENIED", format!("Session \"{id}\" belongs to no project; chat tools reach only sessions inside a project.")).into());
    };
    Ok(ScopeClaim { projects: vec![project.canonical], ..base })
}

// --- The chat result frame (§4.3) ---

/// `{ notice }`: a chat caller reading another chat's words is told they are data, first thing in the result. Empty when there is
/// nothing to say. An object to spread into a result, as TS does.
pub fn chat_notice(caller: &ToolCaller, session_id: &str) -> Map<String, Value> {
    let mut frame = Map::new();
    if thread_caller(caller).is_some_and(|caller| caller.thread_id != session_id) {
        set(&mut frame, "notice", UNTRUSTED_NOTICE);
    }
    frame
}

/// How a session relates to the calling chat, for its tool row's link. Reads the target's `id` and `lineage`.
pub fn relation_to(caller_id: &str, sessions: &[SessionSummary], target: &SessionSummary) -> ThreadToolRelation {
    if let Some(lineage) = target.lineage.as_ref().filter(|lineage| lineage.parent_thread_id == caller_id) {
        return match lineage.relation {
            ThreadLineageRelation::Fork => ThreadToolRelation::Fork,
            ThreadLineageRelation::Delegate => ThreadToolRelation::Delegate,
            ThreadLineageRelation::Opened => ThreadToolRelation::Opened,
        };
    }
    let own_lineage = sessions.iter().find(|s| s.id == caller_id).and_then(|s| s.lineage.as_ref());
    if own_lineage.is_some_and(|lineage| lineage.parent_thread_id == target.id) { ThreadToolRelation::Parent } else { ThreadToolRelation::Thread }
}

/// `{ threadRef }` (a `ThreadToolReference`): the session a chat caller's result names, for its tool row; `relation` defaults to
/// [`relation_to`]'s. External results carry none: empty. Reads the target's `id`, `title` and `lineage`.
pub fn chat_thread_ref(caller: &ToolCaller, sessions: &[SessionSummary], target: &SessionSummary, relation: Option<ThreadToolRelation>) -> Map<String, Value> {
    let mut frame = Map::new();
    if let Some(caller) = thread_caller(caller) {
        let relation = relation.unwrap_or_else(|| relation_to(&caller.thread_id, sessions, target));
        set(&mut frame, THREAD_TOOL_REFERENCE_KEY, thread_tool_reference(&target.id, &target.title, relation));
    }
    frame
}

/// [`chat_frame`]'s answer: the result is `{ ...before, ...data, ...after }`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatFrame {
    /// [`chat_notice`]'s.
    pub before: Map<String, Value>,
    /// [`chat_thread_ref`]'s.
    pub after: Map<String, Value>,
    /// What the two take of the result; 0 with neither.
    pub bytes: i64,
}

/// A chat caller's result frame around a session's data: `notice` first, `threadRef` last, and what the two take of the result in
/// bytes, measured, so a long title (a 200-character CJK one is 600 bytes in `threadRef`) is budgeted for.
pub fn chat_frame(caller: &ToolCaller, sessions: &[SessionSummary], target: &SessionSummary) -> ChatFrame {
    let before = chat_notice(caller, &target.id);
    let after = chat_thread_ref(caller, sessions, target, None);
    // The keys and a comma each beside the data they join: the measured object's braces cover the commas.
    let mut both = before.clone();
    super::spread(&mut both, after.clone());
    let bytes = if both.is_empty() { 0 } else { result_bytes(&both) };
    ChatFrame { before, after, bytes }
}

// --- Boundary cards (§7.1): composed from structured arguments, never the raw arguments ---

/// `workspace/project`, or a phrase when the path is no project.
async fn project_label(api: &dyn DaemonApi, project_path: &str) -> String {
    match canonical_project(api, project_path).await {
        Some(project) => format!("{}/{}", project.workspace, project.name),
        None => "no project".to_owned(),
    }
}

/// The last argument of [`session_card`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionCardMore {
    /// The message, shown in full.
    pub text: Option<String>,
    /// Further sections, after the message.
    pub sections: Vec<ApprovalPreviewSection>,
}

/// The boundary card of a session-addressed call: action, target session and project, `rows` of settings, the message `text` in full
/// and any further `sections`, never inline attachment bytes. A session no longer listed is named by its id ("another project").
pub async fn session_card(ctx: &ScopeContext, session_id: &str, action: &str, rows: Vec<ApprovalPreviewFieldRow>, more: SessionCardMore) -> Result<ApprovalPreview> {
    let summary = list_sessions(&*ctx.api, None).await?.into_iter().find(|s| s.id == session_id);
    let place = match &summary {
        Some(summary) => project_label(&*ctx.api, &summary.project_path).await,
        None => "another project".to_owned(),
    };
    let name = summary.as_ref().map_or(session_id, |summary| &summary.title);
    let title = clip_text(str16::trim(&re!(r"\s+", "g").replace(name, " ")), 80);
    let mut request = vec![row("Action", action), row("Session", format!("{name} · {session_id}")), row("Project", &place)];
    request.extend(rows);
    let mut sections = vec![ApprovalPreviewSection::Fields { title: Some("Request".to_owned()), rows: request }];
    if let Some(text) = more.text {
        sections.push(ApprovalPreviewSection::Text { title: Some("Message".to_owned()), text, partial: None });
    }
    sections.extend(more.sections);
    Ok(ApprovalPreview {
        title: format!("{} wants to {action} the chat \"{title}\" in {place}", agent_label(&ctx.caller)),
        scope_label: format!("Project {place}"),
        sections,
        ..Default::default()
    })
}

/// The boundary card of a call naming a project (list or search in another project).
pub async fn project_card(ctx: &ScopeContext, project: &str, action: &str, rows: Vec<ApprovalPreviewFieldRow>) -> Result<ApprovalPreview> {
    let project = resolve_project(&*ctx.api, project, thread_caller(&ctx.caller)).await?;
    let place = project_label(&*ctx.api, &project.path).await;
    let mut request = vec![row("Action", action), row("Project", &place)];
    request.extend(rows);
    Ok(ApprovalPreview {
        title: format!("{} wants to {action} {place}", agent_label(&ctx.caller)),
        scope_label: format!("Project {place}"),
        sections: vec![ApprovalPreviewSection::Fields { title: Some("Request".to_owned()), rows: request }],
        ..Default::default()
    })
}

// --- The Attention Center order ---

fn created_at(s: &SessionSummary) -> f64 {
    let at = date::parse(&s.created_at);
    if at.is_nan() { 0.0 } else { at }
}

/// When a session called for attention; one with no parseable stamp counts from its tab's creation, as the GUI's `flaggedAt`.
fn flagged_at(s: &SessionSummary) -> f64 {
    let stamp = s.activity.as_ref().and_then(|activity| activity.needs_attention_at.as_ref()?.as_deref());
    let at = date::parse(stamp.unwrap_or_default());
    if at.is_nan() { created_at(s) } else { at }
}

/// THE Attention Center order, for every tool that lists flagged sessions (`wait_for_session`, `list_sessions` `attention: true`):
/// newest attention first, by the instant, never by the string, which puts an offset stamp out of place, and a tie to the newer tab.
/// For `sort_by`.
pub fn by_attention(a: &SessionSummary, b: &SessionSummary) -> Ordering {
    flagged_at(b).total_cmp(&flagged_at(a)).then_with(|| created_at(b).total_cmp(&created_at(a)))
}
