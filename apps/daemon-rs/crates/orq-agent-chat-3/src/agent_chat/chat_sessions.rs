//! Port of apps/daemon/src/agent-chat/chat-sessions.ts
//!
//! Chat tabs as first-class sessions beside the PTY sessions (spec §5.2, §6.1).
//!
//! A chat tab is a `SessionSummary` with `kind: "agent-chat"` that no PTY backs. It shares one per-project `order` space with the terminals (a
//! user drags a chat tab and a bash tab into one strip) and it shares `sessions.json`, where the record carries the §5.2 `chat` block.
//!
//! `sessions.json` stays **tab metadata only**; the agent host is the source of truth for thread state (§5.2). Nothing here folds events or
//! holds a timeline.
use super::busy_switch::SwitchState;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_1::agent_chat::lineage::LineageSessions;
use orq_api_5::api_pkg::{SessionActivity, SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSessionSummaryFields, ChatBusySwitchState, ChatLimitFailover, ChatUsageLimitState, PendingMergeBack, ScheduledPrompt, ThreadLineage,
};
use orq_config_3::config_pkg::{AgentChatHome, SessionChatRecord, SessionRecord};
use orq_root_6::sessions::SessionLifecycle;
use rt::{ErrorClass, Result};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// A refusal the route maps to a 400.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSessionError {
    pub message: String,
    /// A code of the §6.2 list, or a daemon one (`SESSION_UNAVAILABLE`, `BOX_NOT_READY`, a profile refusal's).
    pub code: String,
    /// Set with `CONVERSATION_ALREADY_OPEN`: the tab that already owns the conversation.
    pub owner_session_id: Option<String>,
}
impl ChatSessionError {
    /// `new ChatSessionError(message)`: code `SESSION_UNAVAILABLE`.
    pub fn new(message: impl Into<String>) -> Self {
        Self::with_code(message, "SESSION_UNAVAILABLE")
    }
    /// `new ChatSessionError(message, code)`.
    pub fn with_code(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self { message: message.into(), code: code.into(), owner_session_id: None }
    }
    /// The third argument, laid over an error.
    pub fn owned_by(mut self, session_id: impl Into<String>) -> Self {
        self.owner_session_id = Some(session_id.into());
        self
    }
}
impl ErrorClass for ChatSessionError {
    fn name(&self) -> Cow<'static, str> {
        "ChatSessionError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> rt::json::Map<String, rt::json::Value> {
        self.owner_session_id.iter().map(|id| ("ownerSessionId".to_owned(), id.as_str().into())).collect()
    }
}

/// The argument of [`ChatSessionManager::create`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatSessionCreateInput {
    pub id: String,
    pub ref_id: String,
    pub title: String,
    pub project_path: String,
    pub cwd: String,
    pub order: i64,
    /// "" for the system login.
    pub account_id: String,
    pub home: AgentChatHome,
    /// Now when `None`.
    pub created_at: Option<String>,
    /// The workflow run or knowledge indexer run that started this tab, already validated by the route.
    pub owner: Option<SessionOwner>,
    /// The thread this one was forked from or delegated by (spec 2026-10-14 §6), already checked.
    pub lineage: Option<ThreadLineage>,
    /// A keyed fork's requested fork point (`AgentChatService::fork_session`), persisted with the tab.
    pub fork_fingerprint: Option<String>,
    /// A fork tab the host has not answered for yet (`AgentChatService::reconcile_forks`).
    pub fork_unconfirmed: bool,
    /// The host has not created the thread yet (`SessionSummary.chat_pending`); see [`ChatSessionManager::confirm_created`].
    pub pending: bool,
    /// The Agent Profile the chat launches with; `None` = Global.
    pub profile_id: Option<String>,
    /// An unattended chat (MCP, workflow): its profile never falls back to Global.
    pub unattended: bool,
}

/// One chat tab.
struct ChatSession {
    summary: SessionSummary,
    /// The §5.2 block persisted into `sessions.json`; its recovery, switch and scheduled-prompt records are kept whole, unknown fields
    /// included.
    chat: SessionChatRecord,
}

/// The constructor argument of [`ChatSessionManager`]. The default asks nobody.
#[derive(Clone)]
pub struct ChatSessionManagerOptions {
    /// A persisted field changed: write `sessions.json` again.
    pub request_persist: Rc<dyn Fn()>,
}
impl Default for ChatSessionManagerOptions {
    fn default() -> Self {
        Self { request_persist: Rc::new(|| {}) }
    }
}

/// Owns the chat tabs. Deliberately *not* an `ISessionManager`: it has no PTY, no scrollback and no input.
/// [`ChatAwareSessionManager`](super::session_router::ChatAwareSessionManager) joins it to the PTY backend behind the one interface the
/// daemon's routes already use.
///
/// Every reader gets a copy of a summary. Each setter answers the new summary, or `None` when there is no such tab or nothing changed; it
/// emits "updated" (and asks for a write, when the field is persisted) only on a change, after the change is in place.
pub struct ChatSessionManager {
    options: ChatSessionManagerOptions,
    /// Emits `created`, `updated`, `closed`; the other events never fire.
    pub lifecycle: SessionLifecycle,
    sessions: RefCell<IndexMap<String, ChatSession>>,
    /// Threads whose tab is gone but whose host-side delete has not been acknowledged. Persisted with the index so the retry survives a
    /// restart.
    pending_deletes: RefCell<IndexSet<String>>,
}
impl ChatSessionManager {
    pub fn new(options: ChatSessionManagerOptions) -> Rc<Self> {
        Rc::new(Self { options, lifecycle: SessionLifecycle::default(), sessions: RefCell::default(), pending_deletes: RefCell::default() })
    }

    pub fn has(&self, id: &str) -> bool {
        self.sessions.borrow().contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).map(|session| session.summary.clone())
    }

    /// The chat tabs of a project, or all of them, in creation order.
    pub fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let sessions = self.sessions.borrow();
        let rows = sessions.values().map(|session| &session.summary);
        rows.filter(|summary| project_path.is_none_or(|path| summary.project_path == path)).cloned().collect()
    }

    /// A keyed fork tab's requested fork point, if it was opened as one (spec 2026-10-14 §6).
    pub fn fork_fingerprint(&self, id: &str) -> Option<String> {
        self.sessions.borrow().get(id)?.chat.fork_fingerprint.clone()
    }

    /// Fork tabs the host has not answered for yet: their fork is in flight, or its answer was lost.
    pub fn unconfirmed_forks(&self) -> Vec<String> {
        todo!()
    }

    /// Plain chat tabs whose host create never answered (a daemon restart in between): to reconcile.
    pub fn unconfirmed_creates(&self) -> Vec<String> {
        todo!()
    }

    /// The last sequence this tab was rendered at, for a §6.3 reconnect; 0 for no such tab.
    pub fn last_seq(&self, id: &str) -> i64 {
        self.sessions.borrow().get(id).map_or(0, |session| session.chat.last_seq)
    }

    /// Monotonic: a stale frame can never rewind a tab's cursor.
    pub fn note_seq(&self, id: &str, seq: i64) {
        todo!()
    }

    /// The account ids a live chat tab pins, for the idle-account refresher.
    pub fn live_account_ids(&self) -> IndexSet<String> {
        todo!()
    }

    /// Open a tab. An id already open is a [`ChatSessionError`].
    pub fn create(&self, input: ChatSessionCreateInput) -> Result<SessionSummary> {
        todo!()
    }

    /// Rename a tab; a blank title becomes `fallback`.
    pub fn rename(&self, id: &str, title: &str, fallback: &str) -> Option<SessionSummary> {
        todo!()
    }

    /// Forget the tab; false when there is none. The host-side thread delete is the caller's job (§6.1), queued here first.
    pub fn close(&self, id: &str) -> bool {
        todo!()
    }

    /// Take back a tab its own create never finished: the host refused the thread, so there is nothing to delete there. Unlike
    /// [`Self::close`] no host delete is queued, and the "closed" event says `rolled_back`, so nothing reads it as the user closing a tab.
    pub fn discard(&self, id: &str) -> bool {
        todo!()
    }

    /// The unacknowledged deletes, for persistence and for replay on adoption.
    pub fn pending_thread_deletes(&self) -> Vec<String> {
        self.pending_deletes.borrow().iter().cloned().collect()
    }

    /// The host confirmed (or definitively 404'd) the delete: stop retrying.
    pub fn resolve_thread_delete(&self, id: &str) {
        todo!()
    }

    /// Restore the queue from the index on boot.
    pub fn adopt_pending_deletes(&self, ids: &[String]) {
        todo!()
    }

    /// Re-point a tab at another managed account (§3.4's account switch); `account_id` "" is the system login.
    ///
    /// Both spellings move together on purpose: `summary.account_id` is what the tab badge and [`Self::live_account_ids`] read, and
    /// `chat.account_id`/`chat.home` are what `sessions.json` persists and what a daemon restart rebuilds the summary from. Writing one
    /// without the other survives until the next restart and then silently reverts.
    pub fn set_account(&self, id: &str, account_id: &str, home: AgentChatHome) -> Option<SessionSummary> {
        todo!()
    }

    /// Record the chat's Agent Profile (`None` = Global) once the host has it: a profile switch, or the refresh at a session start (a
    /// deleted profile's fallback). Persisted; "updated" only on a change, so a client's chip and the delete confirmation's count follow.
    pub fn set_profile(&self, id: &str, profile_id: Option<&str>) -> Option<SessionSummary> {
        todo!()
    }

    /// The chat's Agent Profile, or `Some(None)` (Global); `None` for no such tab.
    pub fn profile_of(&self, id: &str) -> Option<Option<String>> {
        self.sessions.borrow().get(id).map(|session| session.chat.profile_id.clone())
    }

    /// Whether the chat was launched unattended (`CreateAgentChatSessionFields.unattended`).
    pub fn is_unattended(&self, id: &str) -> bool {
        self.sessions.borrow().get(id).is_some_and(|session| session.chat.unattended == Some(true))
    }

    /// The chat's usage-limit recovery state (`SessionSummary.usage_limit`), or `None` when it is not limited.
    pub fn usage_limit_of(&self, id: &str) -> Option<ChatUsageLimitState> {
        todo!()
    }

    /// Set (or clear, `None`) the chat's usage-limit recovery state: persisted on the tab record and published with an explicit `null` when
    /// cleared (a client merges summaries field-wise).
    pub fn set_usage_limit(&self, id: &str, state: Option<ChatUsageLimitState>) -> Option<SessionSummary> {
        todo!()
    }

    /// The "switched account after a usage limit" notice (`SessionSummary.limit_failover`), or `None`.
    pub fn limit_failover_of(&self, id: &str) -> Option<ChatLimitFailover> {
        todo!()
    }

    /// Set or clear (`None`) that notice; persisted.
    pub fn set_limit_failover(&self, id: &str, failover: Option<ChatLimitFailover>) -> Option<SessionSummary> {
        todo!()
    }

    /// The busy account switch in flight on the chat (`SessionSummary.account_switch`), or `None`.
    pub fn account_switch_of(&self, id: &str) -> Option<ChatBusySwitchState> {
        todo!()
    }

    /// The busy switch's private nonce (persisted, never published), or `None`.
    pub fn account_switch_nonce_of(&self, id: &str) -> Option<String> {
        self.sessions.borrow().get(id)?.chat.account_switch.as_ref()?.nonce.clone()
    }

    /// Set (or clear, `None`) the busy account switch: persisted on the tab record and published, with an explicit `null` when cleared (a
    /// client merges summaries field-wise). `nonce` is kept on the record only; a rewrite without one keeps the stored one.
    pub fn set_account_switch(&self, id: &str, state: Option<SwitchState>) -> Option<SessionSummary> {
        todo!()
    }

    /// The chat's scheduled prompts, in send order (empty when none).
    pub fn scheduled_prompts_of(&self, id: &str) -> Vec<ScheduledPrompt> {
        todo!()
    }

    /// Replace the chat's scheduled prompts: persisted on the tab record, each keeping the unknown fields its stored record had, and published
    /// on the summary; `[]` once the last one left, never by dropping the key (a client merges summaries field-wise).
    pub fn set_scheduled_prompts(&self, id: &str, prompts: &[ScheduledPrompt]) -> Option<SessionSummary> {
        todo!()
    }

    /// Record the lineage the host resolved for a fork (spec 2026-10-14 §6): its fork point is only known once the host has cut the parent's
    /// conversation. `None` only for no such tab.
    pub fn set_lineage(&self, id: &str, lineage: &ThreadLineage) -> Option<SessionSummary> {
        todo!()
    }

    /// The host created the tab's thread: `chat_pending` goes to `false` (explicitly: a client merges summaries field by field), announced so a
    /// view that met `THREAD_NOT_FOUND` while it was being created connects again. Nothing is announced for a tab that was not pending, whose
    /// summary is answered all the same.
    pub fn confirm_created(&self, id: &str) -> Option<SessionSummary> {
        todo!()
    }

    /// The merges a tab sent or is owed that the parent has not taken (spec 2026-10-14 §6), published by the lineage service. Derived, never
    /// persisted.
    pub fn set_pending_merges(&self, id: &str, merges: &[PendingMergeBack]) -> Option<SessionSummary> {
        todo!()
    }

    /// Set one tab's order; used by the shared cross-kind reorder. Whether it moved.
    pub fn set_order(&self, id: &str, order: i64) -> bool {
        todo!()
    }

    /// Replace the §6.4 fields of a tab and publish "updated" only when something actually changed: the summary service runs off a live stream
    /// and must not turn every heartbeat into a broadcast.
    pub fn apply_fields(&self, id: &str, fields: &AgentChatSessionSummaryFields) -> Option<SessionSummary> {
        todo!()
    }

    /// Attach the live activity snapshot the ladder resolved (§6.4). Announces nothing.
    pub fn set_activity(&self, id: &str, activity: Option<SessionActivity>) -> Option<SessionSummary> {
        todo!()
    }

    /// Records to persist into `sessions.json` beside the PTY ones.
    pub fn records(&self) -> Vec<SessionRecord> {
        todo!()
    }

    /// Boot: adopt the `agent-chat` records read out of `sessions.json`. A record without the `chat` block is skipped here rather than
    /// resurrected as a half-thread; the tolerant parse already dropped the malformed ones, so one bad chat record can never poison the index
    /// (§5.2).
    pub fn adopt(&self, records: &[SessionRecord]) {
        todo!()
    }
}
impl LineageSessions for ChatSessionManager {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ChatSessionManager::get(self, id)
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        ChatSessionManager::list(self, project_path)
    }
}
