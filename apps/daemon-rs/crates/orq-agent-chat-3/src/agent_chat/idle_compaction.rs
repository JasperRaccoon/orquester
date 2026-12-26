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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, IdleCompactionCandidate};
use orq_config_3::config_pkg::AgentPrefs;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::Logger;
use rt::events::Subscription;
use rt::promise::Promise;
use rt::{LocalBoxFuture, Result};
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
    /// One lane per chat: every decision about a chat runs in it, one after another. The value is its tail.
    lanes: RefCell<IndexMap<String, Promise<()>>>,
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
            lanes: RefCell::default(),
            started: Cell::default(),
            stopped: Cell::default(),
            on_closed: RefCell::default(),
        })
    }

    /// Follow the tabs' closing.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Bind the daemon's own API (built after the services): every chat is decided again.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    pub fn stop(&self) {
        todo!()
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// The summary poll's read of a chat: the host's candidate (`None`: none), after the tab's own fields were updated from the same read.
    /// Decided again only when something it reads moved.
    pub fn on_candidate(self: &Rc<Self>, id: &str, candidate: Option<IdleCompactionCandidate>) {
        todo!()
    }

    /// The setting moved: every chat is decided again (off cancels, on arms).
    pub fn prefs_changed(self: &Rc<Self>) {
        todo!()
    }
}
