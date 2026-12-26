//! Port of apps/daemon/src/agent-chat/summary.ts
//!
//! The daemon's coarse view of every chat thread (spec §6.4).
//!
//! It reads `GET /threads/:id/summary` on the agent-host socket, the host's own projection of the seven derived fields, and from that one
//! read produces everything the daemon owes the rest of the app:
//!
//! 1. the seven `SessionSummary` fields, so every surface that already reads only a `SessionSummary` (tab strip, Attention Center, command
//!    palette, push gate) keeps working with no thread subscription;
//! 2. `session.activity`, resolved by the ONE ladder of `activity_ladder.rs` (never re-derived per surface), plus the coarse bus events;
//! 3. the "needs your input" / "finished" pushes, produced from protocol state instead of bells and hooks, behind the existing 30 s
//!    per-session per-type debounce and §6.4's liveness suppression.
//!
//! **Why a poll rather than a subscription.** `backgroundLiveness` lives in an in-memory registry inside the host (§3.1: "deliberately not
//! persisted"), so no fold over `events.ndjson` can produce it and the host's per-thread event stream does not carry it: `…/summary` is its
//! only source. The poll is scoped to threads that have an open tab, runs only while at least one exists, and is skipped entirely while the
//! host is not healthy, so an idle daemon costs nothing. Nothing higher-rate than this ever rides the bus.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::activity_ladder::ChatPushType;
use orq_agent_chat_2::agent_chat::host_client::HostClient;
use orq_agent_chat_2::agent_chat::host_directory::HostDirectory;
use orq_agent_chat_2::agent_chat::secret_requests::SecretRequestRegistry;
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionManager;
use orq_agent_host_server_1::agent_host::server::{AgentHostPendingRequest, AgentHostThreadUsageLimits};
use orq_api_5::api_pkg::{SessionActivity, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSessionSummaryFields, AgentProvidersChangedPayload, IdleCompactionCandidate, ThreadUsageLimitNotice,
};
use orq_root_5::push::{PushService, StructuralPushType};
use rt::console::Logger;
use rt::json::Value;
use rt::time::Timer;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Where the bus events go, as `Rc<dyn SummaryBroadcaster>`: the daemon's `Broadcaster` is one.
pub use orq_root_3::broadcaster::EventPublisher as SummaryBroadcaster;
/// One pending approval card as [`SummarySecretRequests::approvals`] answers it: id and sanitised title.
pub use orq_agent_chat_2::agent_chat::tool_approvals::PendingToolApprovalTitle;

/// How often the open tabs' summaries are re-read. Fast enough that a tab's dot and a "needs your input" push feel immediate, slow enough to
/// be free: each tick is one small JSON read per OPEN chat tab over a local unix socket.
const SUMMARY_POLL_INTERVAL_MS: i64 = 1_500;

/// A read that hangs must never stall the next tick.
const SUMMARY_READ_TIMEOUT_MS: i64 = 5_000;

/// The pushes a chat thread produces, as `Rc<dyn SummaryPush>`. The service starts them and awaits none.
#[async_trait(?Send)]
pub trait SummaryPush {
    /// "needs your input", "finished" or "has a plan ready".
    async fn notify_structural(&self, session: &SessionSummary, r#type: ChatPushType);
    /// Whether [`Self::notify_approval_needed`] exists (it is optional in TS). Without it the card's needs-input transition pushes the
    /// structural "needs your input" instead.
    fn has_notify_approval_needed(&self) -> bool {
        false
    }
    /// An Orquester approval card opened (unified MCP design 2026-10-15 §7.5): a push titled "Approval needed: <title>" deep-linking to the
    /// session, with NO action button (approval happens only on the card) and no value. Called only when
    /// [`Self::has_notify_approval_needed`]; an error is logged by its name.
    async fn notify_approval_needed(&self, _session: &SessionSummary, _card_title: &str) -> rt::Result<()> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl SummaryPush for PushService {
    async fn notify_structural(&self, session: &SessionSummary, r#type: ChatPushType) {
        let r#type = match r#type {
            ChatPushType::NeedsInput => StructuralPushType::NeedsInput,
            ChatPushType::Finished => StructuralPushType::Finished,
            ChatPushType::PlanReady => StructuralPushType::PlanReady,
        };
        PushService::notify_structural(self, session, r#type).await;
    }
    fn has_notify_approval_needed(&self) -> bool {
        true
    }
    async fn notify_approval_needed(&self, session: &SessionSummary, card_title: &str) -> rt::Result<()> {
        PushService::notify_approval_needed(self, session, card_title).await;
        Ok(())
    }
}

/// The constructor argument of [`AgentChatSummaryService`]. No listener is called while the service holds a borrow, so each may call back
/// into it.
#[derive(Clone)]
pub struct AgentChatSummaryOptions {
    /// The routing client (`RoutingHostClient`) in the daemon: each thread's summary is read from the host that owns it, so a thread on a
    /// retiring host (spec 2026-11-01 P2.4 R25) is folded, and fires every listener below, exactly like one on the primary.
    pub client: Rc<dyn HostClient>,
    pub chat: Rc<ChatSessionManager>,
    pub broadcaster: Rc<dyn SummaryBroadcaster>,
    pub push: Rc<dyn SummaryPush>,
    /// False while the (primary) host is restarting or foreign: the poll then idles, unless `directory` still lists a retiring host, whose
    /// threads keep running and are still read. `None`: always healthy.
    pub is_host_healthy: Option<Rc<dyn Fn() -> bool>>,
    /// Only `hosts` is read.
    pub directory: Option<Rc<dyn HostDirectory>>,
    /// Only `warn` is used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// A turn of this thread reached a settled state. The supervisor's version drain-restart (§3.1 case 3) waits on "no thread has an active
    /// turn", and this is what lets a deploy hand over the moment the host goes quiet instead of on the next 15 s health tick.
    pub on_turn_settled: Option<Rc<dyn Fn(&str)>>,
    /// This thread's background liveness went from live to none. The same drain window as `on_turn_settled`: the §3.1 restart also waits on
    /// subagent fleets and watch loops, which have no turn to settle.
    pub on_background_work_ended: Option<Rc<dyn Fn(&str)>>,
    /// A thread reported a NEW live account-usage reading (its `usageLimits` moved since the last poll). The daemon's usage service takes it
    /// for the account named, so usage follows every model response. An error is logged.
    pub on_usage_limits: Option<Rc<dyn Fn(ThreadUsageReading) -> rt::Result<()>>>,
    /// `(thread_id, notice)`: a thread's current usage limit (`AgentHostThreadSummary::usage_limit`) on its first read and whenever it moves:
    /// a limit appearing, its row or parked state changing, or it clearing (`None`). Never called for a host older than the field. The
    /// usage-limit recovery (`limit_recovery.rs`) is the listener. An error is logged.
    pub on_usage_limit_notice: Option<Rc<dyn Fn(&str, Option<ThreadUsageLimitNotice>) -> rt::Result<()>>>,
    /// `(thread_id, candidate)`: a thread's idle-compaction candidate (`AgentHostThreadSummary::idle_compaction`) on every read, after the
    /// tab's own fields were updated from the same read: the idle compaction (`idle_compaction.rs`) decides again only when its inputs moved.
    /// Never called for a host older than the field. An error is logged.
    pub on_idle_compaction_candidate: Option<Rc<dyn Fn(&str, Option<IdleCompactionCandidate>) -> rt::Result<()>>>,
}
impl AgentChatSummaryOptions {
    /// The required ones, with every optional one absent.
    pub fn new(
        client: Rc<dyn HostClient>,
        chat: Rc<ChatSessionManager>,
        broadcaster: Rc<dyn SummaryBroadcaster>,
        push: Rc<dyn SummaryPush>,
    ) -> Self {
        Self {
            client,
            chat,
            broadcaster,
            push,
            is_host_healthy: None,
            directory: None,
            logger: None,
            on_turn_settled: None,
            on_background_work_ended: None,
            on_usage_limits: None,
            on_usage_limit_notice: None,
            on_idle_compaction_candidate: None,
        }
    }
}

/// A thread's live account-usage reading, with the tab's registry entry.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadUsageReading {
    pub thread_id: String,
    /// The tab's registry entry (`claude`, `codex`, …); empty when the tab has none.
    pub ref_id: String,
    pub limits: AgentHostThreadUsageLimits,
}

/// The host's own fields and requests as last read, before the daemon's secret requests are folded in.
#[derive(Clone)]
struct HostReading {
    fields: AgentChatSessionSummaryFields,
    pending: Vec<AgentHostPendingRequest>,
}

/// What the service remembers per thread, beyond the summary itself.
#[derive(Clone)]
struct ThreadState {
    fields: AgentChatSessionSummaryFields,
    host: HostReading,
    activity: SessionActivity,
    /// The open requests as of the last poll, keyed by request id. Diffed against the next poll so `agentChat.pending` fires once per open
    /// and once per close, never once per tick (§6.4: nothing higher-rate rides the bus).
    pending: IndexMap<String, AgentHostPendingRequest>,
    /// The instant of the last poll folded in (the `now` behind its stamp). A settled turn whose `completed_at` is later settled since we last
    /// looked.
    polled_at: i64,
}

/// One pending `request_secret` card as [`SummarySecretRequests::list`] answers it. Never its prompt or a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarySecretRequest {
    pub request_id: String,
    pub name: String,
}

/// The daemon's own pending cards, which the host does not know: `request_secret` cards and (unified MCP design 2026-10-15 §7.5) Orquester
/// approval cards. Used as `Rc<dyn SummarySecretRequests>`.
pub trait SummarySecretRequests {
    /// The thread's pending secret cards, oldest first.
    fn list(&self, thread_id: &str) -> Vec<SummarySecretRequest>;
    /// The thread's pending approval cards (`ToolApprovalRegistry::pending_titles`), oldest first. None by default (optional in TS).
    fn approvals(&self, _thread_id: &str) -> Vec<PendingToolApprovalTitle> {
        Vec::new()
    }
}

/// The registry alone is a source without approval cards.
impl SummarySecretRequests for SecretRequestRegistry {
    fn list(&self, thread_id: &str) -> Vec<SummarySecretRequest> {
        SecretRequestRegistry::list(self, thread_id)
            .into_iter()
            .map(|request| SummarySecretRequest { request_id: request.request_id, name: request.name })
            .collect()
    }
}

/// The pending-request id a secret card is announced under (`agentChat.pending`).
pub fn secret_pending_request_id(request_id: &str) -> String {
    format!("secret:{request_id}")
}

/// The pending-request id an approval card is announced under (`agentChat.pending`).
pub fn approval_pending_request_id(approval_id: &str) -> String {
    format!("approval:{approval_id}")
}

/// The Attention Center's and the push's words for a pending approval card.
pub fn approval_needed_title(card_title: &str) -> String {
    format!("Approval needed: {card_title}")
}

/// The summary poll and everything it derives. Shared as `Rc<AgentChatSummaryService>`.
pub struct AgentChatSummaryService {
    opts: AgentChatSummaryOptions,
    threads: RefCell<IndexMap<String, ThreadState>>,
    secret_requests: RefCell<Option<Rc<dyn SummarySecretRequests>>>,
    /// Approval cards already pushed, per thread, for each card's life: a card is pushed at most once even when its thread's state is dropped
    /// and re-adopted (a host 404, `forget`, a handover). Pruned to the thread's pending cards on every fold, and with the tab.
    pushed_approvals: RefCell<IndexMap<String, IndexSet<String>>>,
    /// The `observed_at` of each thread's last usage reading handed on.
    usage_observed_at: RefCell<IndexMap<String, String>>,
    /// Each thread's last usage-limit notice handed on, as a comparable key ("" = none).
    limit_notice_keys: RefCell<IndexMap<String, String>>,
    timer: RefCell<Option<Timer>>,
    polling: Cell<bool>,
    /// True once one poll round has completed; before that the view is unknown.
    polled_once: Cell<bool>,
}
impl AgentChatSummaryService {
    /// A service that polls nothing until [`Self::start`].
    pub fn new(opts: AgentChatSummaryOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            threads: RefCell::default(),
            secret_requests: RefCell::default(),
            pushed_approvals: RefCell::default(),
            usage_observed_at: RefCell::default(),
            limit_notice_keys: RefCell::default(),
            timer: RefCell::default(),
            polling: Cell::default(),
            polled_once: Cell::default(),
        })
    }

    /// Start the poll. Idempotent.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Stop the poll and await an in-flight tick. Test/teardown helper.
    pub async fn stop_and_wait(&self) {
        todo!()
    }

    /// Drop what we know about a thread: the tab was closed, so no further activity or push may be produced for it.
    pub fn forget(&self, thread_id: &str) {
        todo!()
    }

    /// Threads whose last summary reported live background work (a subagent fleet, a watch loop): the daemon's own view for the §3.1
    /// drain-restart (`SupervisorAdapters::background_work_thread_ids`), which a host from before `GET /health` carried the field cannot
    /// report itself. During an update it is the union over every host, each thread as its owner reported it.
    pub fn threads_with_background_liveness(&self) -> Vec<String> {
        todo!()
    }

    /// The coarse `agent.providers.changed` of §6.4; the client re-reads §6.3. The default payload names no adapter.
    pub fn publish_providers_changed(&self, payload: AgentProvidersChangedPayload) {
        todo!()
    }

    /// One tick: re-read every open chat tab's summary. Never fails. Does nothing while another tick is in flight.
    pub async fn refresh_all(self: &Rc<Self>) {
        todo!()
    }

    /// False until the first poll round has completed. The supervisor's boot adoption runs BEFORE the poll starts, so a stale host it wants to
    /// drain must not be judged on an empty view: [`Self::threads_with_background_liveness`] is "unknown", not "none", until this flips.
    pub fn has_polled(&self) -> bool {
        self.polled_once.get()
    }

    /// Fold the daemon's `request_secret` cards into each thread's attention (design 2026-10-14 §5): a pending card is a pending question, so
    /// the `has_pending_user_input` field, the needs-input rung and its push, and an `agentChat.pending` "question" whose title names the
    /// secret, never its prompt or a value. The source's approvals (Orquester approval cards, unified MCP §7.5) fold in the same way, titled
    /// "Approval needed: <title>".
    pub fn set_secret_requests(&self, source: Rc<dyn SummarySecretRequests>) {
        *self.secret_requests.borrow_mut() = Some(source);
    }

    /// A thread's secret cards changed: re-resolve it now from the host fields last read. Events and pushes have started when it returns.
    pub fn secret_requests_changed(self: &Rc<Self>, thread_id: &str) {
        todo!()
    }
}

/// The summary's `usageLimit`: `None` when the host does not send the field (older host), `Some(None)` when it says the thread is not limited
/// (or sent a malformed notice, which is dropped, never trusted: the recovery would schedule a resume on it), else the notice.
pub fn sanitize_usage_limit_notice(value: &Value) -> Option<Option<ThreadUsageLimitNotice>> {
    todo!()
}

/// `AgentHostThreadSummary::idle_compaction`, validated field-wise: `None` from a host older than the field, `Some(None)` for none or a
/// malformed one (nothing is scheduled on a guess).
pub fn sanitize_idle_compaction_candidate(value: &Value) -> Option<Option<IdleCompactionCandidate>> {
    todo!()
}
