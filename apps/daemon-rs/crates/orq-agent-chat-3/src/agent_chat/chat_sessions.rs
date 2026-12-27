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
use orq_api_5::api_pkg::{RegistryKind, SessionActivity, SessionOwner, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSessionSummaryFields, ChatBusySwitchState, ChatLimitFailover, ChatUsageLimitState, DelegateView, PendingMergeBack, ScheduledPrompt,
    ScheduledPromptView, ThreadLineage, scheduled_prompt_view,
};
use orq_config_3::config_pkg::{
    AgentChatHome, ChatBusySwitchRecord, ChatLimitFailoverRecord, ChatUsageLimitRecord, ScheduledPromptRecord, SessionChatRecord, SessionRecord,
    SessionRecordKind,
};
use orq_root_6::sessions::{SessionClosed, SessionLifecycle};
use rt::json::{Map, Value};
use rt::{ErrorClass, Result, str16};
use serde::Serialize;
use serde::de::DeserializeOwned;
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "ownerSessionId", "name"]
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

    /// The ids of the tabs whose chat block passes `test`.
    fn ids_where(&self, test: impl Fn(&SessionChatRecord) -> bool) -> Vec<String> {
        let sessions = self.sessions.borrow();
        sessions.values().filter(|session| test(&session.chat)).map(|session| session.summary.id.clone()).collect()
    }

    /// One setter: `change` answers whether it changed the tab; "updated" goes out then (and a write is asked for, with `persist`).
    fn update(&self, id: &str, persist: bool, change: impl FnOnce(&mut ChatSession) -> bool) -> Option<SessionSummary> {
        let summary = {
            let mut sessions = self.sessions.borrow_mut();
            let session = sessions.get_mut(id)?;
            if !change(session) {
                return None;
            }
            session.chat.note_keys();
            session.summary.clone()
        };
        self.lifecycle.updated.emit(&summary);
        if persist {
            (self.options.request_persist)();
        }
        Some(self.latest(summary))
    }

    /// A tab's summary as it is now, once its event went out: what a listener changed on the spot is in the setter's answer. `emitted` when a
    /// listener closed the tab.
    fn latest(&self, emitted: SessionSummary) -> SessionSummary {
        self.get(&emitted.id).unwrap_or(emitted)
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
        self.ids_where(|chat| chat.fork_unconfirmed == Some(true))
    }

    /// Plain chat tabs whose host create never answered (a daemon restart in between): to reconcile.
    pub fn unconfirmed_creates(&self) -> Vec<String> {
        self.ids_where(|chat| chat.create_unconfirmed == Some(true))
    }

    /// The last sequence this tab was rendered at, for a §6.3 reconnect; 0 for no such tab.
    pub fn last_seq(&self, id: &str) -> i64 {
        self.sessions.borrow().get(id).map_or(0, |session| session.chat.last_seq)
    }

    /// Monotonic: a stale frame can never rewind a tab's cursor.
    pub fn note_seq(&self, id: &str, seq: i64) {
        match self.sessions.borrow_mut().get_mut(id) {
            Some(session) if seq > session.chat.last_seq => session.chat.last_seq = seq,
            _ => return,
        }
        (self.options.request_persist)();
    }

    /// The account ids a live chat tab pins, for the idle-account refresher.
    pub fn live_account_ids(&self) -> IndexSet<String> {
        let sessions = self.sessions.borrow();
        sessions.values().filter_map(|session| session.summary.account_id.clone()).filter(|id| !id.is_empty()).collect()
    }

    /// Open a tab. An id already open is a [`ChatSessionError`].
    pub fn create(&self, input: ChatSessionCreateInput) -> Result<SessionSummary> {
        if self.has(&input.id) {
            return Err(ChatSessionError::new(format!("Session \"{}\" already exists.", input.id)).into());
        }
        let summary = SessionSummary {
            id: input.id.clone(),
            kind: RegistryKind::AgentChat,
            ref_id: input.ref_id,
            account_id: Some(input.account_id.clone()).filter(|id| !id.is_empty()),
            title: input.title,
            project_path: input.project_path,
            cwd: input.cwd,
            // A chat tab has no PTY; the size fields stay at the schema's defaults so every surface reading a `SessionSummary` keeps its shape.
            cols: 0,
            rows: 0,
            // `status` is the TAB's liveness, not the thread's. It stays `running` for as long as the tab exists, including while the thread's
            // session is in `error`, which is a recoverable state the user retries into with `/session/stop` or a new turn. `exited` would make
            // every client drop the tab. The thread's own state is `chat_session_status` (§6.4), and the ladder already surfaces an error as
            // `activity`, which is what the tab strip and the Attention Center colour a chat row from.
            status: SessionStatus::Running,
            order: input.order,
            created_at: input.created_at.unwrap_or_else(rt::date::now_iso),
            owner: input.owner,
            lineage: input.lineage,
            chat_pending: (input.pending || input.fork_unconfirmed).then_some(true),
            profile_id: Some(input.profile_id.clone()),
            ..Default::default()
        };
        let chat = SessionChatRecord {
            thread_id: input.id.clone(),
            account_id: input.account_id,
            home: input.home,
            last_seq: 0,
            fork_fingerprint: input.fork_fingerprint,
            fork_unconfirmed: input.fork_unconfirmed.then_some(true),
            create_unconfirmed: (input.pending && !input.fork_unconfirmed).then_some(true),
            profile_id: input.profile_id,
            unattended: input.unattended.then_some(true),
            ..Default::default()
        };
        self.sessions.borrow_mut().insert(input.id, ChatSession { summary: summary.clone(), chat });
        self.lifecycle.created.emit(&summary);
        (self.options.request_persist)();
        Ok(self.latest(summary))
    }

    /// Rename a tab; a blank title becomes `fallback`.
    pub fn rename(&self, id: &str, title: &str, fallback: &str) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            let title = str16::trim(title);
            session.summary.title = if title.is_empty() { fallback } else { title }.to_owned();
            true
        })
    }

    /// Forget the tab; false when there is none. The host-side thread delete is the caller's job (§6.1), queued here first.
    pub fn close(&self, id: &str) -> bool {
        if self.sessions.borrow_mut().shift_remove(id).is_none() {
            return false;
        }
        // Queue the cascade BEFORE the tab is forgotten is announced: if the host is down right now, §3.3's reconcile would otherwise find an
        // orphan with a cursor and a continuation marker and resume it: a provider child and tokens spent for a tab nobody is looking at.
        self.pending_deletes.borrow_mut().insert(id.to_owned());
        self.lifecycle.closed.emit(&SessionClosed { id: id.to_owned(), rolled_back: None });
        (self.options.request_persist)();
        true
    }

    /// Take back a tab its own create never finished: the host refused the thread, so there is nothing to delete there. Unlike
    /// [`Self::close`] no host delete is queued, and the "closed" event says `rolled_back`, so nothing reads it as the user closing a tab.
    pub fn discard(&self, id: &str) -> bool {
        if self.sessions.borrow_mut().shift_remove(id).is_none() {
            return false;
        }
        self.lifecycle.closed.emit(&SessionClosed { id: id.to_owned(), rolled_back: Some(true) });
        (self.options.request_persist)();
        true
    }

    /// The unacknowledged deletes, for persistence and for replay on adoption.
    pub fn pending_thread_deletes(&self) -> Vec<String> {
        self.pending_deletes.borrow().iter().cloned().collect()
    }

    /// The host confirmed (or definitively 404'd) the delete: stop retrying.
    pub fn resolve_thread_delete(&self, id: &str) {
        if self.pending_deletes.borrow_mut().shift_remove(id) {
            (self.options.request_persist)();
        }
    }

    /// Restore the queue from the index on boot.
    pub fn adopt_pending_deletes(&self, ids: &[String]) {
        self.pending_deletes.borrow_mut().extend(ids.iter().filter(|id| !id.is_empty()).cloned());
    }

    /// Re-point a tab at another managed account (§3.4's account switch); `account_id` "" is the system login.
    ///
    /// Both spellings move together on purpose: `summary.account_id` is what the tab badge and [`Self::live_account_ids`] read, and
    /// `chat.account_id`/`chat.home` are what `sessions.json` persists and what a daemon restart rebuilds the summary from. Writing one
    /// without the other survives until the next restart and then silently reverts.
    pub fn set_account(&self, id: &str, account_id: &str, home: AgentChatHome) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            if session.chat.account_id == account_id && session.chat.home == home {
                return false;
            }
            session.chat.account_id = account_id.to_owned();
            session.chat.home = home;
            // `None`, never `""`: the summary's account id is absent for the system identity, which is the shape every client already renders.
            session.summary.account_id = Some(account_id.to_owned()).filter(|id| !id.is_empty());
            true
        })
    }

    /// Record the chat's Agent Profile (`None` = Global) once the host has it: a profile switch, or the refresh at a session start (a
    /// deleted profile's fallback). Persisted; "updated" only on a change, so a client's chip and the delete confirmation's count follow.
    pub fn set_profile(&self, id: &str, profile_id: Option<&str>) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            if session.chat.profile_id.as_deref() == profile_id {
                return false;
            }
            session.chat.profile_id = profile_id.map(str::to_owned);
            session.summary.profile_id = Some(session.chat.profile_id.clone());
            true
        })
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
        public_usage_limit(self.sessions.borrow().get(id)?.chat.usage_limit.as_ref()?)
    }

    /// Set (or clear, `None`) the chat's usage-limit recovery state: persisted on the tab record and published with an explicit `null` when
    /// cleared (a client merges summaries field-wise).
    pub fn set_usage_limit(&self, id: &str, state: Option<ChatUsageLimitState>) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            let before = session.chat.usage_limit.as_ref();
            let next = state.as_ref().and_then(|state| with_unknown_fields(before.map(|before| before.extra.clone()), state));
            if same_json(&before, &next.as_ref()) {
                return false;
            }
            session.summary.usage_limit = Some(next.as_ref().and_then(public_usage_limit));
            session.chat.usage_limit = next;
            true
        })
    }

    /// The "switched account after a usage limit" notice (`SessionSummary.limit_failover`), or `None`.
    pub fn limit_failover_of(&self, id: &str) -> Option<ChatLimitFailover> {
        mirrored(self.sessions.borrow().get(id)?.chat.limit_failover.as_ref()?)
    }

    /// Set or clear (`None`) that notice; persisted.
    pub fn set_limit_failover(&self, id: &str, failover: Option<ChatLimitFailover>) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            let before = session.chat.limit_failover.as_ref();
            let next = failover.as_ref().and_then(|failover| with_unknown_fields(before.map(|before| before.extra.clone()), failover));
            if same_json(&before, &next.as_ref()) {
                return false;
            }
            session.summary.limit_failover = Some(next.as_ref().and_then(mirrored));
            session.chat.limit_failover = next;
            true
        })
    }

    /// The busy account switch in flight on the chat (`SessionSummary.account_switch`), or `None`.
    pub fn account_switch_of(&self, id: &str) -> Option<ChatBusySwitchState> {
        mirrored(self.sessions.borrow().get(id)?.chat.account_switch.as_ref()?)
    }

    /// The busy switch's private nonce (persisted, never published), or `None`.
    pub fn account_switch_nonce_of(&self, id: &str) -> Option<String> {
        self.sessions.borrow().get(id)?.chat.account_switch.as_ref()?.nonce.clone()
    }

    /// Set (or clear, `None`) the busy account switch: persisted on the tab record and published, with an explicit `null` when cleared (a
    /// client merges summaries field-wise). `nonce` is kept on the record only; a rewrite without one keeps the stored one.
    pub fn set_account_switch(&self, id: &str, state: Option<SwitchState>) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            let before = session.chat.account_switch.as_ref();
            let next = state.as_ref().and_then(|state| {
                // The nonce is none of `ChatBusySwitchState`'s own keys: a rewrite keeps the stored one, before the state's.
                let kept = before.map(|before| {
                    let mut kept = before.extra.clone();
                    if let Some(nonce) = &before.nonce {
                        kept.insert("nonce".into(), nonce.as_str().into());
                    }
                    kept
                });
                let mut next: ChatBusySwitchRecord = with_unknown_fields(kept, &state.state)?;
                next.nonce = state.nonce.clone().or(next.nonce);
                Some(next)
            });
            if same_json(&before, &next.as_ref()) {
                return false;
            }
            session.summary.account_switch = Some(next.as_ref().and_then(mirrored));
            session.chat.account_switch = next;
            true
        })
    }

    /// The chat's scheduled prompts, in send order (empty when none).
    pub fn scheduled_prompts_of(&self, id: &str) -> Vec<ScheduledPrompt> {
        let sessions = self.sessions.borrow();
        let records = sessions.get(id).and_then(|session| session.chat.scheduled_prompts.as_deref()).unwrap_or_default();
        records.iter().filter_map(public_scheduled_prompt).collect()
    }

    /// Replace the chat's scheduled prompts: persisted on the tab record, each keeping the unknown fields its stored record had, and published
    /// on the summary; `[]` once the last one left, never by dropping the key (a client merges summaries field-wise).
    pub fn set_scheduled_prompts(&self, id: &str, prompts: &[ScheduledPrompt]) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            let before = session.chat.scheduled_prompts.as_deref().unwrap_or_default();
            let next: Vec<ScheduledPromptRecord> = prompts
                .iter()
                .filter_map(|prompt| {
                    let previous = before.iter().rfind(|record| record.id == prompt.id);
                    with_unknown_fields(previous.map(|record| record.extra.clone()), prompt)
                })
                .collect();
            if same_json(&before, &next.as_slice()) {
                return false;
            }
            session.summary.scheduled_prompts = Some(prompt_views(&next));
            session.chat.scheduled_prompts = Some(next).filter(|next| !next.is_empty());
            true
        })
    }

    /// Record the lineage the host resolved for a fork (spec 2026-10-14 §6): its fork point is only known once the host has cut the parent's
    /// conversation. `None` only for no such tab.
    pub fn set_lineage(&self, id: &str, lineage: &ThreadLineage) -> Option<SessionSummary> {
        self.update(id, true, |session| {
            session.summary.lineage = Some(lineage.clone());
            // The host's answer is in: the fork is confirmed, its thread exists.
            session.chat.fork_unconfirmed = None;
            if session.summary.chat_pending == Some(true) {
                session.summary.chat_pending = Some(false);
            }
            true
        })
    }

    /// The host created the tab's thread: `chat_pending` goes to `false` (explicitly: a client merges summaries field by field), announced so a
    /// view that met `THREAD_NOT_FOUND` while it was being created connects again. Nothing is announced for a tab that was not pending, whose
    /// summary is answered all the same.
    pub fn confirm_created(&self, id: &str) -> Option<SessionSummary> {
        let (summary, persist) = {
            let mut sessions = self.sessions.borrow_mut();
            let session = sessions.get_mut(id)?;
            if session.summary.chat_pending != Some(true) {
                return Some(session.summary.clone());
            }
            session.summary.chat_pending = Some(false);
            let persist = session.chat.fork_unconfirmed == Some(true) || session.chat.create_unconfirmed == Some(true);
            session.chat.fork_unconfirmed = None;
            session.chat.create_unconfirmed = None;
            (session.summary.clone(), persist)
        };
        if persist {
            (self.options.request_persist)();
        }
        self.lifecycle.updated.emit(&summary);
        Some(self.latest(summary))
    }

    /// The merges a tab sent or is owed that the parent has not taken (spec 2026-10-14 §6), published by the lineage service. Derived, never
    /// persisted.
    pub fn set_pending_merges(&self, id: &str, merges: &[PendingMergeBack]) -> Option<SessionSummary> {
        self.update(id, false, |session| {
            if session.summary.pending_merges.as_deref().unwrap_or_default() == merges {
                return false;
            }
            // Cleared as `[]`, never by dropping the key: a client merges a summary into the one it holds field by field, and a missing key would
            // leave its last list (and its buttons) up.
            session.summary.pending_merges = Some(merges.to_vec());
            true
        })
    }

    /// Set one tab's order; used by the shared cross-kind reorder. Whether it moved.
    pub fn set_order(&self, id: &str, order: i64) -> bool {
        let moved = self.update(id, false, |session| std::mem::replace(&mut session.summary.order, order) != order);
        moved.is_some()
    }

    /// Replace the §6.4 fields of a tab and publish "updated" only when something actually changed: the summary service runs off a live stream
    /// and must not turn every heartbeat into a broadcast.
    pub fn apply_fields(&self, id: &str, fields: &AgentChatSessionSummaryFields) -> Option<SessionSummary> {
        self.update(id, false, |session| {
            // REPLACE, never merge: a `hello` frame from a restarted host carries the whole truth, and a merge would leave a stale
            // `background_liveness` from an in-memory registry that no longer exists (§3.1, §6.4).
            let mut next = fields.clone();
            // Replaced like the rest; one the host stopped sending is cleared with an explicit null, since a client merges summaries field-wise.
            if next.delegate_view.is_none() {
                next.delegate_view = session.summary.chat.delegate_view.as_ref().map(|_| None);
            }
            if same_derived_fields(&session.summary.chat, &next) {
                return false;
            }
            session.summary.chat = next;
            true
        })
    }

    /// Attach the live activity snapshot the ladder resolved (§6.4). Announces nothing.
    pub fn set_activity(&self, id: &str, activity: Option<SessionActivity>) -> Option<SessionSummary> {
        let mut sessions = self.sessions.borrow_mut();
        let session = sessions.get_mut(id)?;
        session.summary.activity = activity;
        Some(session.summary.clone())
    }

    /// Records to persist into `sessions.json` beside the PTY ones.
    pub fn records(&self) -> Vec<SessionRecord> {
        let sessions = self.sessions.borrow();
        let records = sessions.values().map(|ChatSession { summary, chat }| SessionRecord {
            id: summary.id.clone(),
            title: summary.title.clone(),
            order: summary.order,
            project_path: summary.project_path.clone(),
            ref_id: summary.ref_id.clone(),
            kind: SessionRecordKind::AgentChat,
            cwd: summary.cwd.clone(),
            created_at: summary.created_at.clone(),
            account_id: summary.account_id.clone(),
            cols: None,
            rows: None,
            chat: Some(chat.clone()),
            // workflows §5.10: persisted so the Workflow chip and the tab sweeper survive a restart.
            owner: summary.owner.as_ref().and_then(mirrored),
            // Spec 2026-10-14 §6: a parent's children are the tabs naming it here.
            lineage: summary.lineage.as_ref().and_then(mirrored),
            box_id: None,
        });
        records.collect()
    }

    /// Boot: adopt the `agent-chat` records read out of `sessions.json`. A record without the `chat` block is skipped here rather than
    /// resurrected as a half-thread; the tolerant parse already dropped the malformed ones, so one bad chat record can never poison the index
    /// (§5.2).
    pub fn adopt(&self, records: &[SessionRecord]) {
        let mut sessions = self.sessions.borrow_mut();
        for record in records {
            let Some(chat) = record.chat.as_ref().filter(|_| record.kind == SessionRecordKind::AgentChat) else { continue };
            if sessions.contains_key(&record.id) {
                continue;
            }
            let prompts = chat.scheduled_prompts.as_ref().filter(|prompts| !prompts.is_empty());
            let summary = SessionSummary {
                id: record.id.clone(),
                kind: RegistryKind::AgentChat,
                ref_id: record.ref_id.clone(),
                account_id: record.account_id.clone(),
                title: record.title.clone(),
                project_path: record.project_path.clone(),
                cwd: record.cwd.clone(),
                cols: 0,
                rows: 0,
                status: SessionStatus::Running,
                order: record.order,
                created_at: record.created_at.clone(),
                // The tolerant parse already dropped a malformed owner (never the record), and a malformed lineage, or a fork point that did not
                // read on its own.
                owner: record.owner.as_ref().and_then(mirrored),
                lineage: record.lineage.as_ref().and_then(mirrored),
                // A fork or a create whose host answer never came: still being reconciled.
                chat_pending: (chat.fork_unconfirmed == Some(true) || chat.create_unconfirmed == Some(true)).then_some(true),
                profile_id: Some(chat.profile_id.clone()),
                usage_limit: chat.usage_limit.as_ref().map(public_usage_limit),
                limit_failover: chat.limit_failover.as_ref().map(mirrored),
                account_switch: chat.account_switch.as_ref().map(mirrored),
                scheduled_prompts: prompts.map(|prompts| prompt_views(prompts)),
                ..Default::default()
            };
            let chat = SessionChatRecord { scheduled_prompts: prompts.cloned(), ..chat.clone() };
            sessions.insert(record.id.clone(), ChatSession { summary, chat });
        }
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

/// A value as the type that mirrors it on the other side (`@orquester/config`'s record of an `@orquester/api` state, or back): the same fields
/// under the same names. What the target does not know is left out: a summary never carries the unknown fields a newer daemon may have written.
fn mirrored<T: DeserializeOwned>(value: &impl Serialize) -> Option<T> {
    rt::json::from_value(rt::json::to_value(value)).ok()
}

/// The stored block's own fields in their usual order: those a caller adds come last.
fn public_usage_limit(record: &ChatUsageLimitRecord) -> Option<ChatUsageLimitState> {
    let state = ChatUsageLimitState { key_order: Default::default(), ..mirrored(record)? };
    state.note_keys();
    Some(state)
}

/// A stored prompt's own fields, in their usual order.
fn public_scheduled_prompt(record: &ScheduledPromptRecord) -> Option<ScheduledPrompt> {
    Some(ScheduledPrompt { origin: Default::default(), ..mirrored(record)? })
}

/// `next` behind the fields this build does not know of what it replaces (AGENTS.md: preserve unknown fields).
fn with_unknown_fields<T: DeserializeOwned>(kept: Option<Map<String, Value>>, next: &impl Serialize) -> Option<T> {
    let mut record = kept.unwrap_or_default();
    if let Value::Object(next) = rt::json::to_value(next) {
        record.extend(next);
    }
    rt::json::from_value(record.into()).ok()
}

/// TS compares the text, so the keys' order too.
fn same_json(a: &impl Serialize, b: &impl Serialize) -> bool {
    rt::json::stringify(a) == rt::json::stringify(b)
}

/// The stored prompts as the summary shows them.
fn prompt_views(records: &[ScheduledPromptRecord]) -> Vec<ScheduledPromptView> {
    records.iter().filter_map(public_scheduled_prompt).map(|prompt| scheduled_prompt_view(&prompt)).collect()
}

/// Only the derived §6.4 fields are compared: never `activity`, which is derived from them.
fn same_derived_fields(a: &AgentChatSessionSummaryFields, b: &AgentChatSessionSummaryFields) -> bool {
    a.has_pending_approvals.unwrap_or(false) == b.has_pending_approvals.unwrap_or(false)
        && a.has_pending_user_input.unwrap_or(false) == b.has_pending_user_input.unwrap_or(false)
        && a.has_actionable_proposed_plan.unwrap_or(false) == b.has_actionable_proposed_plan.unwrap_or(false)
        && a.background_liveness.flatten() == b.background_liveness.flatten()
        && a.chat_session_status == b.chat_session_status
        && a.latest_turn.as_ref().and_then(Option::as_ref) == b.latest_turn.as_ref().and_then(Option::as_ref)
        // goals §4.7: every field of the goal summary is what a surface renders.
        && a.goal.as_ref().and_then(Option::as_ref) == b.goal.as_ref().and_then(Option::as_ref)
        && same_delegate_view(a.delegate_view.as_ref().and_then(Option::as_ref), b.delegate_view.as_ref().and_then(Option::as_ref))
}

/// A delegated child's model and preview, as its parent's strip renders them. The preview's `at` is not compared: a streaming message moves it
/// on every write while its cut text stays the same, and that alone is no reason to broadcast.
fn same_delegate_view(a: Option<&DelegateView>, b: Option<&DelegateView>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return a.is_none() && b.is_none() };
    let shown = |view: &DelegateView| view.preview.as_ref().map(|preview| (preview.kind, preview.text.clone()));
    a.model == b.model && shown(a) == shown(b)
}

#[cfg(test)]
#[path = "chat_sessions_test.rs"]
mod chat_sessions_test;
