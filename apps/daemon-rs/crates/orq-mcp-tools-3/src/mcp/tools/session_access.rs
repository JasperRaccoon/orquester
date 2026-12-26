//! Port of apps/daemon/src/mcp/tools/session-access.ts
//!
//! The session-addressed families' shared helpers (unified MCP design 2026-10-15 §4.3, §5.1, §5.2, §7.1, §13 a): the scope claim of
//! a call naming one session, content rights, the chat result frame (`notice`, `threadRef`), the boundary cards of a session- or
//! project-addressed call, and the Attention Center order. A module of its own, below every family that uses it (`sessions.rs`,
//! `output.rs`, `requests.rs`, `search.rs`, `messages.rs`, `lineage.rs`, `watch.rs`), so none of them imports another for these.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ApprovalPreviewSection, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalPreviewFieldRow, ThreadToolRelation};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_2::mcp::addressing::CanonicalProject;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, ScopeClaim, ScopeContext, ThreadCaller, ToolCaller};
use rt::Result;
use serde_json::{Map, Value};
use std::cmp::Ordering;

// --- The caller ---

/// The calling chat, or `None` for an external caller.
pub fn thread_caller(caller: &ToolCaller) -> Option<&ThreadCaller> {
    caller.thread()
}

/// The caller as a card's title names it ("An agent" for an external caller).
pub fn agent_label(caller: &ToolCaller) -> String {
    todo!()
}

// --- Content rights and the scope claim (§5.1, §5.2, §13 a) ---

/// Whether a chat caller may read the CONTENT of a target project without a card (§5.2, §13 a): its own project always; another
/// project of its workspace from `auto`; any other project (and every project when the caller has none) only in `full-access`. A
/// target in no project never is. The caller itself (`is_self`, false by default in TS) always is.
pub fn has_content_rights(caller: &ThreadCaller, project: Option<&CanonicalProject>, is_self: bool) -> bool {
    todo!()
}

/// Each distinct `project_path` of `sessions`, canonical (`None`: no project).
pub async fn canonical_projects(api: &dyn DaemonApi, sessions: &[SessionSummary]) -> IndexMap<String, Option<CanonicalProject>> {
    todo!()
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
    todo!()
}

/// The scope claim of a call naming one session (§5.1): the session and, for a chat caller, its canonical project, which the gate
/// classifies (the caller itself is its own project: no project claimed). A session in no project is refused to chat callers (it
/// lies in no project they could be allowed into). External callers claim the session only: they are full trust, and the tool
/// validates the address itself. `claim` is the rest of the claim (`ScopeClaim { reads, writes, …, ..Default::default() }`): its
/// `projects` and `sessions` are this function's to set, whatever it holds.
pub async fn session_claim(ctx: &ScopeContext, session_id: &str, claim: ScopeClaim) -> Result<ScopeClaim> {
    todo!()
}

// --- The chat result frame (§4.3) ---

/// `{ notice }`: a chat caller reading another chat's words is told they are data, first thing in the result. Empty when there is
/// nothing to say. An object to spread into a result, as TS does.
pub fn chat_notice(caller: &ToolCaller, session_id: &str) -> Map<String, Value> {
    todo!()
}

/// How a session relates to the calling chat, for its tool row's link. Reads the target's `id` and `lineage`.
pub fn relation_to(caller_id: &str, sessions: &[SessionSummary], target: &SessionSummary) -> ThreadToolRelation {
    todo!()
}

/// `{ threadRef }` (a `ThreadToolReference`): the session a chat caller's result names, for its tool row; `relation` defaults to
/// [`relation_to`]'s. External results carry none: empty. Reads the target's `id`, `title` and `lineage`.
pub fn chat_thread_ref(caller: &ToolCaller, sessions: &[SessionSummary], target: &SessionSummary, relation: Option<ThreadToolRelation>) -> Map<String, Value> {
    todo!()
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
    todo!()
}

// --- Boundary cards (§7.1): composed from structured arguments, never the raw arguments ---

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
    todo!()
}

/// The boundary card of a call naming a project (list or search in another project).
pub async fn project_card(ctx: &ScopeContext, project: &str, action: &str, rows: Vec<ApprovalPreviewFieldRow>) -> Result<ApprovalPreview> {
    todo!()
}

// --- The Attention Center order ---

/// THE Attention Center order, for every tool that lists flagged sessions (`wait_for_session`, `list_sessions` `attention: true`):
/// newest attention first, by the instant, never by the string, which puts an offset stamp out of place, and a tie to the newer tab.
/// For `sort_by`.
pub fn by_attention(a: &SessionSummary, b: &SessionSummary) -> Ordering {
    todo!()
}
