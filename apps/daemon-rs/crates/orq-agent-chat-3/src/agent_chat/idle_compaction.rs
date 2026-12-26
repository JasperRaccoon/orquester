//! Port of apps/daemon/src/agent-chat/idle-compaction.ts
//!
//! Idle Claude compaction (beta): send `/compact` to an idle Claude chat two minutes before its prompt cache expires (`idle_compaction.rs` of
//! the agent-chat API holds the rule).
//!
//! The host reports each chat's [`IdleCompactionCandidate`] on its summary (the latest completed turn and when the cache it left expires) and
//! the summary poll hands it here on every read ([`ChatIdleCompaction::on_candidate`]) together with the tab's own state. For a chat whose
//! setting (`claudeIdleCompaction`, its account's override first) is `beforeCacheExpires`, this service:
//!
//! 1. computes the window `[expiresAt - 2 min, expiresAt)` with `idle_compaction_window`, which holds every guard (a delegate or workflow
//!    chat, a newer or unsettled turn, a pending approval, question, plan, merge, background work or continuing goal, under 200k tokens,
//!    cache gone);
//! 2. arms one timer per chat for the window's start; any change of the inputs re-decides it, so a new message, a new turn, a pending request,
//!    the tab closing or the setting changing cancels or moves it;
//! 3. when it fires, posts `compact {commandId: "idle-compact:<chat>:<turn>", idle: {turnId}}` through `DaemonApi`, exactly as the GUI's
//!    Compact. The command id is the same for one turn whoever posts it, so the host's receipts make a repeat (a retry, a daemon restarted in
//!    between) a no-op; the `idle` precondition makes the host refuse it when the chat moved on after the daemon looked.
//!
//! **Nothing is persisted here, on purpose.** Everything the window needs is derived from the thread's `events.ndjson` (the host's fold): a
//! daemon restart re-reads every open chat's summary on its first poll and re-arms the same timers, an agent-host restart or handover answers
//! the same candidate from its log, and a window that closed while nobody was watching is skipped: its cache is gone, so compacting would pay
//! the read it was meant to save. T3 Code keeps these timers in memory only and loses them on a restart.
use super::chat_sessions::ChatSessionManager;
use super::lanes::Lanes;
use super::limit_recovery::limit_command_id;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{SYSTEM_ACCOUNT_ID, SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatCommandName, AgentChatSessionSummaryFields, IDLE_COMPACTION_COMMAND_PREFIX, IdleCompactionCandidate, IdleCompactionTab,
    IdleCompactionWindow, agent_chat_command_path, idle_compaction_window,
};
use orq_config_3::config_pkg::{AgentPrefs, IdleCompactionMode, resolve_idle_compaction};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::{Logged, Logger, inspect_fields};
use rt::events::Subscription;
use rt::{LocalBoxFuture, Result, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A post the host could not take (restarting, daemon API not bound yet) is tried again after this.
const DEFAULT_RETRY_MS: i64 = 15_000;

/// The tab records the service reads ([`ChatSessionManager`]).
pub trait IdleCompactionChat {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self) -> Vec<SessionSummary>;
    /// Only `closed` is listened to.
    fn lifecycle(&self) -> &SessionLifecycle;
}
impl IdleCompactionChat for ChatSessionManager {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ChatSessionManager::get(self, id)
    }
    fn list(&self) -> Vec<SessionSummary> {
        ChatSessionManager::list(self, None)
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}

/// TS picks `claudeIdleCompaction` and `claudeIdleCompactionByAccount`; `resolve_idle_compaction` takes the whole settings and only those
/// two are read.
pub type IdleCompactionPrefs = AgentPrefs;

/// The constructor argument of [`ChatIdleCompaction`].
#[derive(Clone)]
pub struct IdleCompactionOptions {
    pub chat: Rc<dyn IdleCompactionChat>,
    /// The settings as they are now (`app.json`), read at every decision.
    pub prefs: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<IdleCompactionPrefs>>>,
    /// A registry entry's chat adapter, or `None`.
    pub adapter_of: Rc<dyn Fn(&str) -> Option<AgentAdapterId>>,
    pub clock: Rc<dyn Clock>,
    /// `info`, `warn` and `error` are used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// 15 s when `None`.
    pub retry_ms: Option<i64>,
}

/// The command id of a chat's idle compaction after `turn_id`: one per turn, whoever sends it.
fn idle_compaction_command_id(session_id: &str, turn_id: &str) -> String {
    limit_command_id(IDLE_COMPACTION_COMMAND_PREFIX, session_id, &[turn_id])
}

/// A busy account switch is in flight on the chat.
fn switching(tab: &SessionSummary) -> bool {
    tab.account_switch.as_ref().is_some_and(Option::is_some)
}

/// The tab as the rule reads it.
fn rule_tab(tab: &SessionSummary) -> IdleCompactionTab {
    IdleCompactionTab {
        id: tab.id.clone(),
        // The rule never reads a delegate's view.
        fields: AgentChatSessionSummaryFields { delegate_view: None, ..tab.chat.clone() },
        lineage: tab.lineage.as_ref().map(Into::into),
        pending_merges: tab.pending_merges.as_ref().map(|merges| merges.iter().map(Into::into).collect()),
        workflow_owned: Some(
            matches!(tab.owner, Some(SessionOwner::Workflow(_))) || tab.lineage.as_ref().is_some_and(|lineage| lineage.workflow_owned),
        ),
    }
}

/// What one attempt to post the compaction came to.
enum PostOutcome {
    Sent,
    Unavailable,
    Refused,
}

/// The idle compaction service. In memory only.
pub struct ChatIdleCompaction {
    opts: IdleCompactionOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// Each chat's candidate as the host last reported it.
    candidates: RefCell<IndexMap<String, Option<IdleCompactionCandidate>>>,
    /// Each chat's inputs as last decided, so an unchanged poll costs nothing.
    decided: RefCell<IndexMap<String, String>>,
    /// Told apart by their number (TS compares the timer objects).
    timers: RefCell<IndexMap<String, (u64, ClockTimer)>>,
    next_timer: Cell<u64>,
    /// Idle compactions this process posted and the host took: never posted twice.
    sent: RefCell<IndexSet<String>>,
    /// One lane per chat: every decision about a chat runs in it, one after another.
    lanes: Lanes,
    started: Cell<bool>,
    stopped: Cell<bool>,
    on_closed: RefCell<Option<Subscription>>,
}
impl ChatIdleCompaction {
    pub fn new(opts: IdleCompactionOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            candidates: RefCell::default(),
            decided: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::default(),
            sent: RefCell::default(),
            lanes: Lanes::default(),
            started: Cell::default(),
            stopped: Cell::default(),
            on_closed: RefCell::default(),
        })
    }

    /// Follow the tabs' closing.
    pub fn start(self: &Rc<Self>) {
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        let this = self.clone();
        *self.on_closed.borrow_mut() = Some(self.opts.chat.lifecycle().closed.on(move |closed| this.forget(&closed.id)));
    }

    /// Bind the daemon's own API (built after the services): every chat is decided again.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        *self.api.borrow_mut() = Some(api);
        self.redecide_all();
    }

    pub fn stop(&self) {
        self.stopped.set(true);
        if let Some(closed) = self.on_closed.borrow_mut().take() {
            closed.off();
        }
        let timers = std::mem::take(&mut *self.timers.borrow_mut());
        for (_, timer) in timers.values() {
            timer.cancel();
        }
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        self.lanes.idle().await;
    }

    /// The summary poll's read of a chat: the host's candidate (`None`: none), after the tab's own fields were updated from the same read.
    /// Decided again only when something it reads moved.
    pub fn on_candidate(self: &Rc<Self>, id: &str, candidate: Option<IdleCompactionCandidate>) {
        if self.stopped.get() {
            return;
        }
        let tab = self.opts.chat.get(id);
        let key = tab.map(|tab| json::stringify(&(&candidate, rule_tab(&tab), i32::from(switching(&tab))))).unwrap_or_default();
        self.candidates.borrow_mut().insert(id.to_owned(), candidate);
        if self.decided.borrow().get(id) == Some(&key) {
            return;
        }
        self.decided.borrow_mut().insert(id.to_owned(), key);
        self.decide(id);
    }

    /// The setting moved: every chat is decided again (off cancels, on arms).
    pub fn prefs_changed(self: &Rc<Self>) {
        self.redecide_all();
    }

    fn redecide_all(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        let ids: Vec<String> = self.candidates.borrow().keys().cloned().collect();
        for id in ids {
            self.decide(&id);
        }
    }

    /// The tab closed: nothing more is sent to it.
    fn forget(&self, id: &str) {
        self.cancel(id);
        self.candidates.borrow_mut().shift_remove(id);
        self.decided.borrow_mut().shift_remove(id);
    }

    fn decide(self: &Rc<Self>, id: &str) {
        let (this, chat) = (self.clone(), id.to_owned());
        let decided = async move {
            if let Err(error) = this.evaluate(&chat).await
                && let Some(logger) = &this.opts.logger
            {
                let fields = inspect_fields(&[("sessionId", chat.as_str().into()), ("error", error.to_string().into())]);
                logger.error(&format!("[idle-compaction] a chat could not be scheduled {fields}"));
            }
        };
        self.lanes.run(id, decided).detach();
    }

    fn cancel(&self, id: &str) {
        let timer = self.timers.borrow_mut().shift_remove(id);
        if let Some((_, timer)) = timer {
            timer.cancel();
        }
    }

    fn now_ms(&self) -> i64 {
        self.opts.clock.now().get_time() as i64
    }

    fn wake_at(self: &Rc<Self>, id: &str, at: i64) {
        self.cancel(id);
        if self.stopped.get() {
            return;
        }
        let number = self.next_timer.get();
        self.next_timer.set(number + 1);
        let (this, chat) = (self.clone(), id.to_owned());
        let wake = move || {
            if this.timers.borrow().get(&chat).is_some_and(|(set, _)| *set == number) {
                this.timers.borrow_mut().shift_remove(&chat);
            }
            this.decide(&chat);
        };
        let timer = self.opts.clock.set_timeout(Box::new(wake), (at - self.now_ms()).max(0));
        self.timers.borrow_mut().insert(id.to_owned(), (number, timer));
    }

    /// The window this chat compacts in now, or `None`; reads everything fresh.
    async fn window_of(&self, id: &str) -> Result<Option<IdleCompactionWindow>> {
        let tab = self.opts.chat.get(id);
        let candidate = self.candidates.borrow().get(id).cloned().flatten();
        // A busy account switch in flight (`busy_switch.rs`): a compaction now would fail it.
        let (Some(tab), Some(candidate)) = (tab.filter(|tab| !switching(tab)), candidate) else { return Ok(None) };
        if (self.opts.adapter_of)(&tab.ref_id) != Some(AgentAdapterId::Claude) {
            return Ok(None);
        }
        let prefs = (self.opts.prefs)().await?;
        let account_key = json::non_empty(tab.account_id.as_deref()).unwrap_or(SYSTEM_ACCOUNT_ID);
        if resolve_idle_compaction(&prefs, account_key) != IdleCompactionMode::BeforeCacheExpires {
            return Ok(None);
        }
        Ok(idle_compaction_window(&rule_tab(&tab), Some(&candidate), self.now_ms()))
    }

    async fn evaluate(self: &Rc<Self>, id: &str) -> Result<()> {
        self.cancel(id);
        if self.stopped.get() {
            return Ok(());
        }
        let Some(window) = self.window_of(id).await? else { return Ok(()) };
        let command_id = idle_compaction_command_id(id, &window.turn_id);
        if self.sent.borrow().contains(&command_id) {
            return Ok(());
        }
        let now = self.now_ms();
        if now < window.start_ms {
            self.wake_at(id, window.start_ms);
            return Ok(());
        }
        let api = self.api.borrow().clone();
        let Some(api) = api else {
            // Bound later: `attach_api` decides again; this wake covers a window that would close first.
            self.wake_at(id, (now + self.retry_ms()).min(window.end_ms));
            return Ok(());
        };
        match self.post(&*api, id, &command_id, &window.turn_id).await {
            PostOutcome::Sent => {
                self.sent.borrow_mut().insert(command_id);
                if let Some(logger) = &self.opts.logger {
                    let fields = inspect_fields(&[("sessionId", id.into()), ("turnId", window.turn_id.into())]);
                    logger.info(&format!("[idle-compaction] compacting an idle chat before its prompt cache expires {fields}"));
                }
            }
            PostOutcome::Unavailable if now + self.retry_ms() < window.end_ms => self.wake_at(id, now + self.retry_ms()),
            // Refused: the chat moved on or is busy. The poll's next change decides again.
            PostOutcome::Unavailable | PostOutcome::Refused => {}
        }
        Ok(())
    }

    fn retry_ms(&self) -> i64 {
        self.opts.retry_ms.unwrap_or(DEFAULT_RETRY_MS)
    }

    async fn post(&self, api: &dyn DaemonApi, id: &str, command_id: &str, turn_id: &str) -> PostOutcome {
        let body = json!({"commandId": command_id, "idle": {"turnId": turn_id}});
        let opts = DaemonRequestOptions { body: Some(body), ..Default::default() };
        let Ok(res) = api.request(DaemonMethod::Post, &agent_chat_command_path(id, AgentChatCommandName::Compact), opts).await else {
            return PostOutcome::Unavailable;
        };
        if res.status < 400 {
            return PostOutcome::Sent;
        }
        let code = json::get_str(&res.body, &["error", "code"]);
        if res.status == 503 || code == Some("HOST_UNAVAILABLE") {
            return PostOutcome::Unavailable;
        }
        if let Some(logger) = &self.opts.logger {
            let fields = inspect_fields(&[
                ("sessionId", id.into()),
                ("status", res.status.into()),
                ("code", Logged::or_undefined(code)),
                ("message", Logged::or_undefined(json::get_str(&res.body, &["error", "message"]))),
            ]);
            logger.warn(&format!("[idle-compaction] the chat refused the idle compaction {fields}"));
        }
        PostOutcome::Refused
    }
}
