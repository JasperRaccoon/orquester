//! Port of apps/daemon/src/agent-chat/summary.ts
//!
//! The daemon's coarse view of every chat thread.
//!
//! It reads `GET /threads/:id/summary` on the agent-host socket, the host's own projection of the seven derived fields, and from that one
//! read produces everything the daemon owes the rest of the app:
//!
//! 1. the seven `SessionSummary` fields, so every surface that already reads only a `SessionSummary` (tab strip, Attention Center, command
//!    palette, push gate) keeps working with no thread subscription;
//! 2. `session.activity`, resolved by the ONE ladder of `activity_ladder.rs` (never re-derived per surface), plus the coarse bus events;
//! 3. the "needs your input" / "finished" pushes, produced from protocol state instead of bells and hooks, behind the existing 30 s
//!    per-session per-type debounce and the liveness suppression.
//!
//! **Why a poll rather than a subscription.** `backgroundLiveness` lives in an in-memory registry inside the host ("deliberately not
//! persisted"), so no fold over `events.ndjson` can produce it and the host's per-thread event stream does not carry it: `…/summary` is its
//! only source. The poll is scoped to threads that have an open tab, runs only while at least one exists, and is skipped entirely while the
//! host is not healthy, so an idle daemon costs nothing. Nothing higher-rate than this ever rides the bus.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::activity_ladder::{ChatPushType, push_type_for_fields, resolve_chat_activity};
use orq_agent_chat_2::agent_chat::host_client::{HostClient, HostJsonInit};
use orq_agent_chat_2::agent_chat::host_directory::{HostDirectory, HostRole};
use orq_agent_chat_2::agent_chat::secret_requests::SecretRequestRegistry;
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionManager;
use orq_agent_host_server_1::agent_host::server::extra_routes::AgentHostPendingRequestKind;
use orq_agent_host_server_1::agent_host::server::{AgentHostPendingRequest, AgentHostThreadUsageLimits, agent_host_extra_routes};
use orq_api_5::api_pkg::{SessionActivity, SessionActivityEvent, SessionActivityState, SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentChatGoalSummary, AgentChatPendingEventPayload, AgentChatPendingKind, AgentChatSessionSummaryFields,
    AgentChatTurnEventPayload, AgentGoalStatus, AgentProvidersChangedPayload, BackgroundLiveness, IdleCompactionCandidate, LatestTurnSummary,
    ProviderUsageWindow, ThreadSessionStatus, ThreadUsageLimitNotice, TurnState, UsageLimitKind, parse_delegate_view,
};
use orq_root_5::push::{PushService, StructuralPushType};
use rt::console::Logger;
use rt::json::{self, Map, Value};
use rt::str16;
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
    /// An Orquester approval card opened: a push titled "Approval needed: <title>" deep-linking to the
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
    /// retiring host is folded, and fires every listener below, exactly like one on the primary.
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
    /// A turn of this thread reached a settled state. The supervisor's version drain-restart waits on "no thread has an active
    /// turn", and this is what lets a deploy hand over the moment the host goes quiet instead of on the next 15 s health tick.
    pub on_turn_settled: Option<Rc<dyn Fn(&str)>>,
    /// This thread's background liveness went from live to none. The same drain window as `on_turn_settled`: the restart also waits on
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
    /// and once per close, never once per tick (nothing higher-rate rides the bus).
    pending: IndexMap<String, AgentHostPendingRequest>,
    /// The instant the last poll's read was SENT. The host builds its answer after it, so a settled turn the answer does not show has a later
    /// `completed_at`, however long the answer took.
    polled_at: i64,
    /// A "finished" push withheld because background work was still live; sent when that work ends.
    push_held: bool,
}

/// One pending `request_secret` card as [`SummarySecretRequests::list`] answers it. Never its prompt or a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarySecretRequest {
    pub request_id: String,
    pub name: String,
}

/// The daemon's own pending cards, which the host does not know: `request_secret` cards and Orquester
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
        if self.timer.borrow().is_some() {
            return;
        }
        let service = self.clone();
        let handle = rt::time::set_interval(SUMMARY_POLL_INTERVAL_MS, move || {
            let service = service.clone();
            rt::spawn(async move { service.refresh_all().await }).detach();
        });
        // Unref'd: a poll must never hold the process open on shutdown.
        *self.timer.borrow_mut() = Some(handle.unref());
    }

    fn stop(&self) {
        let timer = self.timer.borrow_mut().take();
        if let Some(timer) = timer {
            timer.clear();
        }
    }

    /// Stop the poll and await an in-flight tick. Test/teardown helper.
    pub async fn stop_and_wait(&self) {
        self.stop();
        // `refresh_all` is re-entrancy guarded, so once `polling` clears nothing is in flight.
        while self.polling.get() {
            rt::promise::tick().await;
        }
    }

    /// Drop what we know about a thread: the tab was closed, so no further activity or push may be produced for it.
    pub fn forget(&self, thread_id: &str) {
        self.threads.borrow_mut().shift_remove(thread_id);
        self.usage_observed_at.borrow_mut().shift_remove(thread_id);
        self.limit_notice_keys.borrow_mut().shift_remove(thread_id);
    }

    /// Threads whose last summary reported live background work (a subagent fleet, a watch loop): the daemon's own view for the
    /// drain-restart (`SupervisorAdapters::background_work_thread_ids`), which a host from before `GET /health` carried the field cannot
    /// report itself. During an update it is the union over every host, each thread as its owner reported it.
    pub fn threads_with_background_liveness(&self) -> Vec<String> {
        let threads = self.threads.borrow();
        threads.iter().filter(|(_, state)| has_background_liveness(&state.fields)).map(|(thread_id, _)| thread_id.clone()).collect()
    }

    /// The coarse `agent.providers.changed`; the client re-reads. The default payload names no adapter.
    pub fn publish_providers_changed(&self, payload: AgentProvidersChangedPayload) {
        self.opts.broadcaster.publish("registry", "agent.providers.changed", json::to_value(&payload));
    }

    /// One tick: re-read every open chat tab's summary. Never fails. Does nothing while another tick is in flight.
    pub async fn refresh_all(self: &Rc<Self>) {
        if self.polling.get() {
            return;
        }
        let healthy = self.opts.is_host_healthy.as_ref().is_none_or(|is_host_healthy| is_host_healthy());
        if !healthy && !self.retiring_host_live() {
            return;
        }
        let ids: Vec<String> = self.opts.chat.list(None).into_iter().map(|session| session.id).collect();
        if ids.is_empty() {
            // Nothing open: drop any stale state and do no I/O at all.
            self.threads.borrow_mut().clear();
            self.polled_once.set(true);
            return;
        }
        self.polling.set(true);
        let service = self.clone();
        // A round once started always ends, whoever awaits it: a caller that goes away must not leave `polling` set.
        rt::spawn(async move {
            let reads = ids.into_iter().map(|id| {
                let service = service.clone();
                async move { service.refresh_thread(&id).await }
            });
            rt::promise::all_settled(reads).await;
            service.polling.set(false);
            service.polled_once.set(true);
        })
        .await;
    }

    /// A retiring host is serving its threads, whatever the primary's state.
    fn retiring_host_live(&self) -> bool {
        self.opts.directory.as_ref().is_some_and(|directory| directory.hosts().iter().any(|host| host.role == HostRole::Retiring))
    }

    /// False until the first poll round has completed. The supervisor's boot adoption runs BEFORE the poll starts, so a stale host it wants to
    /// drain must not be judged on an empty view: [`Self::threads_with_background_liveness`] is "unknown", not "none", until this flips.
    pub fn has_polled(&self) -> bool {
        self.polled_once.get()
    }

    /// Fold the daemon's `request_secret` cards into each thread's attention: a pending card is a pending question, so
    /// the `has_pending_user_input` field, the needs-input rung and its push, and an `agentChat.pending` "question" whose title names the
    /// secret, never its prompt or a value. The source's approvals (Orquester approval cards) fold in the same way, titled
    /// "Approval needed: <title>".
    pub fn set_secret_requests(&self, source: Rc<dyn SummarySecretRequests>) {
        *self.secret_requests.borrow_mut() = Some(source);
    }

    /// A thread's secret cards changed: re-resolve it now from the host fields last read. Events and pushes have started when it returns.
    pub fn secret_requests_changed(self: &Rc<Self>, thread_id: &str) {
        let state = self.threads.borrow().get(thread_id).map(|state| (state.host.clone(), state.polled_at));
        if let Some((host, polled_at)) = state {
            self.apply_fields(thread_id, host, polled_at);
        }
    }

    /// Read one thread's summary and fold it in. A read that fails leaves the last known state alone rather than blanking the tab: a host
    /// restarting mid-poll must not make every tab flicker to "unknown".
    async fn refresh_thread(&self, thread_id: &str) {
        let read_at = rt::time::now_ms();
        let path = agent_host_extra_routes::summary(thread_id);
        let Ok(response) = self.opts.client.json("GET", &path, None, HostJsonInit::timeout(SUMMARY_READ_TIMEOUT_MS)).await else {
            return;
        };
        if response.status == 404 {
            // The host has no such thread (deleted there, or never created). The TAB may still exist here, so close out every request we told
            // clients about rather than leaving a card that can never be answered, and clear what the tab last said of the thread.
            let gone = self.threads.borrow_mut().shift_remove(thread_id);
            if let Some(state) = gone {
                for request in state.pending.values() {
                    self.publish_pending(thread_id, request, false);
                }
                let activity = SessionActivity {
                    state: SessionActivityState::Idle,
                    attention: None,
                    last_output_at: state.activity.last_output_at,
                    needs_attention_at: Some(None),
                };
                self.publish_tab(thread_id, &gone_thread_fields(), activity, None);
            }
            self.limit_notice_keys.borrow_mut().shift_remove(thread_id);
            return;
        }
        if response.status != 200 {
            return;
        }
        let raw = response.value.unwrap_or(Value::Null);
        self.apply_fields(thread_id, HostReading { fields: sanitize_fields(&raw), pending: sanitize_pending_requests(&raw) }, read_at);
        self.apply_usage_limits(thread_id, sanitize_usage_limits(&raw));
        self.apply_usage_limit_notice(thread_id, &raw);
        self.apply_idle_compaction(thread_id, &raw);
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    /// Hand a thread's idle-compaction candidate on. Never fails.
    fn apply_idle_compaction(&self, thread_id: &str, raw: &Value) {
        // `None`: a host older than the field. Nothing is known, nothing is scheduled.
        let Some(candidate) = sanitize_idle_compaction_candidate(raw) else { return };
        if !self.opts.chat.has(thread_id) {
            return;
        }
        if let Some(listener) = &self.opts.on_idle_compaction_candidate
            && let Err(error) = listener(thread_id, candidate)
        {
            self.warn(&format!("agent-chat: idle-compaction listener failed {error:?}"));
        }
    }

    /// Hand a thread's usage-limit notice on when it moved (or on its first read). Never fails.
    fn apply_usage_limit_notice(&self, thread_id: &str, raw: &Value) {
        // `None`: a host older than the field. Nothing is known, nothing is said.
        let Some(notice) = sanitize_usage_limit_notice(raw) else { return };
        if !self.opts.chat.has(thread_id) {
            return;
        }
        let key = notice.as_ref().map_or_else(String::new, |notice| {
            json::stringify(&(&notice.activity_id, &notice.turn_id, &notice.resets_at, notice.parked))
        });
        if self.limit_notice_keys.borrow().get(thread_id) == Some(&key) {
            return;
        }
        self.limit_notice_keys.borrow_mut().insert(thread_id.to_owned(), key);
        if let Some(listener) = &self.opts.on_usage_limit_notice
            && let Err(error) = listener(thread_id, notice)
        {
            self.warn(&format!("agent-chat: usage-limit listener failed {error:?}"));
        }
    }

    /// Hand a thread's usage reading on once per new `observed_at`. Never fails.
    fn apply_usage_limits(&self, thread_id: &str, limits: Option<AgentHostThreadUsageLimits>) {
        let Some(tab) = self.opts.chat.get(thread_id) else {
            self.usage_observed_at.borrow_mut().shift_remove(thread_id);
            return;
        };
        let Some(limits) = limits else { return };
        if self.usage_observed_at.borrow().get(thread_id) == Some(&limits.observed_at) {
            return;
        }
        self.usage_observed_at.borrow_mut().insert(thread_id.to_owned(), limits.observed_at.clone());
        if let Some(listener) = &self.opts.on_usage_limits
            && let Err(error) = listener(ThreadUsageReading { thread_id: thread_id.to_owned(), ref_id: tab.ref_id, limits })
        {
            self.warn(&format!("agent-chat: usage reading listener failed {error:?}"));
        }
    }

    /// Merge the seven fields onto the tab, resolve the ladder, broadcast what changed, and push. `read_at`: when the host fields were read;
    /// a re-resolve between polls keeps the poll's instant.
    fn apply_fields(&self, thread_id: &str, host: HostReading, read_at: i64) {
        if !self.opts.chat.has(thread_id) {
            // A thread the daemon has no tab for (closed here, still live there).
            self.threads.borrow_mut().shift_remove(thread_id);
            self.pushed_approvals.borrow_mut().shift_remove(thread_id);
            return;
        }
        let previous = self.threads.borrow().get(thread_id).cloned();
        let source = self.secret_requests.borrow().clone();
        let secrets = source.as_ref().map(|source| source.list(thread_id)).unwrap_or_default();
        // An approval card is pending user input exactly as a secret card is: the field, the needs-input rung, an
        // `agentChat.pending` row and a push, never its preview.
        let approvals = source.as_ref().map(|source| source.approvals(thread_id)).unwrap_or_default();
        let mut fields = host.fields.clone();
        if !secrets.is_empty() || !approvals.is_empty() {
            fields.has_pending_user_input = Some(true);
        }
        let mut pending_requests = host.pending.clone();
        pending_requests.extend(secrets.iter().map(|request| AgentHostPendingRequest {
            request_id: secret_pending_request_id(&request.request_id),
            kind: AgentHostPendingRequestKind::Question,
            title: format!("Secret requested: {}", request.name),
        }));
        pending_requests.extend(approvals.iter().map(|card| AgentHostPendingRequest {
            request_id: approval_pending_request_id(&card.approval_id),
            kind: AgentHostPendingRequestKind::Question,
            title: approval_needed_title(&card.title),
        }));
        let resolution = resolve_chat_activity(&fields);
        let now_ms = rt::time::now_ms();
        let now_iso = rt::date::iso(now_ms);
        let attention_changed = previous.as_ref().and_then(|state| state.activity.attention) != resolution.attention;
        let previous_pending = previous.as_ref().map(|state| state.pending.clone()).unwrap_or_default();
        let pending = self.publish_pending_transitions(thread_id, &previous_pending, pending_requests);
        // Cards not pushed yet (by id, for the card's life; never by "new since the last poll", which a re-adopted thread would read as new
        // again). Only the oldest pushes; every one is marked.
        let pushed_before = self.pushed_approvals.borrow().get(thread_id).cloned().unwrap_or_default();
        let new_approval = approvals.iter().find(|card| !pushed_before.contains(&card.approval_id));
        let pushed_now: IndexSet<String> = approvals.iter().map(|card| card.approval_id.clone()).collect();
        if pushed_now.is_empty() {
            self.pushed_approvals.borrow_mut().shift_remove(thread_id);
        } else {
            self.pushed_approvals.borrow_mut().insert(thread_id.to_owned(), pushed_now);
        }
        let previous_turn = previous.as_ref().and_then(|state| state.fields.latest_turn.clone().flatten());
        let latest_turn = fields.latest_turn.clone().flatten();
        // `needs_attention_at` is the Attention Center's `flaggedAt` and the MCP `wait_for_session` cursor: it must move
        // whenever something NEW calls for the user, not only when the attention VALUE changes. Two things happen inside one poll with the
        // value unchanged (approval A answered and approval B raised, `needs-input` throughout; a turn that starts and settles, `finished`
        // throughout), and a stamp that did not move hid both from a waiter looping on its cursor. A request that stays open, or a turn that
        // stays settled, keeps its stamp; so does a rewind or a history replay, which move `latest_turn` onto turns that settled long ago.
        let restamp = attention_changed
            || pending.keys().any(|request_id| !previous_pending.contains_key(request_id))
            || previous.as_ref().is_some_and(|state| {
                settled_since(latest_turn.as_ref(), state.polled_at) && !same_settled_turn(previous_turn.as_ref(), latest_turn.as_ref())
            });
        let activity = SessionActivity {
            state: resolution.state,
            attention: resolution.attention,
            // A chat thread has no PTY output; the field stays null rather than pretending to a timestamp the tab never produced.
            last_output_at: previous.as_ref().and_then(|state| state.activity.last_output_at.clone()),
            needs_attention_at: Some(resolution.attention.map(|_| {
                let kept = previous.as_ref().filter(|_| !restamp).and_then(|state| state.activity.needs_attention_at.clone().flatten());
                kept.unwrap_or(now_iso)
            })),
        };
        let push_type = push_type_for_fields(&fields);
        let attention_to_push =
            resolution.attention.is_some() && previous.as_ref().is_some_and(|state| attention_changed || state.push_held);
        let push_held = attention_to_push && push_type.is_none();
        let state = ThreadState { fields: fields.clone(), host, activity: activity.clone(), pending, polled_at: read_at, push_held };
        self.threads.borrow_mut().insert(thread_id.to_owned(), state);
        // Background work ending reopens the drain window exactly as a turn settling does: a deploy's handover otherwise waits for the
        // next 15 s health tick.
        if previous.as_ref().is_some_and(|state| has_background_liveness(&state.fields))
            && !has_background_liveness(&fields)
            && let Some(listener) = &self.opts.on_background_work_ended
        {
            listener(thread_id);
        }

        self.publish_tab(thread_id, &fields, activity, previous.as_ref().map(|state| &state.activity));

        self.publish_turn_transition(thread_id, previous_turn.as_ref(), latest_turn.as_ref());

        // Push only on a NEW attention, never on every tick that keeps it raised, and never on the FIRST observation of a thread.
        //
        // No `previous` means the daemon is *discovering* this thread's state, not watching it change: after a restart (every deploy) the
        // first poll reads a long-settled turn as a brand-new "finished" attention and would push one notification per open chat tab for work
        // the user saw hours ago. The in-memory 30 s debounce resets with the process, so it is no backstop. Seed the baseline silently; push
        // only on a transition we actually observed. Same guard covers re-adoption after `forget()` or a host handover.
        //
        // An approval card is the exception: it only ever opens live (cards do not survive a restart), so a NEW one pushes its own "Approval
        // needed: <title>" even on a thread seen for the first time: one push per newly seen card, the oldest when several appear at once.
        let approval_pushed = new_approval.is_some_and(|card| self.push_approval(thread_id, &card.title));
        // Gated on the attention VALUE, never on the stamp: a restamp alone (the next approval under a still-raised `needs-input`) must not
        // push again.
        let Some(push_type) = push_type.filter(|_| attention_to_push) else { return };
        // The card's own push already said it.
        if approval_pushed && push_type == ChatPushType::NeedsInput {
            return;
        }
        let Some(summary) = self.opts.chat.get(thread_id) else { return };
        // The Knowledge Graph indexer's worker chats are background machinery: never a push.
        if matches!(summary.owner, Some(SessionOwner::KnowledgeIndexer(_))) {
            return;
        }
        let push = self.opts.push.clone();
        rt::spawn(async move { push.notify_structural(&summary, push_type).await }).detach();
    }

    /// Push "Approval needed: <title>" when the push service can; false when it cannot (the structural push then speaks).
    fn push_approval(&self, thread_id: &str, card_title: &str) -> bool {
        if !self.opts.push.has_notify_approval_needed() {
            return false;
        }
        let Some(summary) = self.opts.chat.get(thread_id) else { return false };
        // A Knowledge Graph worker chat is the plugin's background machinery (its watcher answers what it asks,
        // `knowledge/linking/daemon-workers.ts`), never the user's to answer: no push (and "pushed", so the structural push stays quiet too).
        if matches!(summary.owner, Some(SessionOwner::KnowledgeIndexer(_))) {
            return true;
        }
        let (push, logger, card_title) = (self.opts.push.clone(), self.opts.logger.clone(), card_title.to_owned());
        rt::spawn(async move {
            if let Err(error) = push.notify_approval_needed(&summary, &card_title).await
                && let Some(logger) = logger
            {
                logger.warn(&format!("agent-chat: approval push failed {}", error.name()));
            }
        })
        .detach();
        true
    }

    /// The tab's own copy of the fields and the activity (the tab strip reads them off the summary), announced where they moved.
    fn publish_tab(
        &self,
        thread_id: &str,
        fields: &AgentChatSessionSummaryFields,
        activity: SessionActivity,
        before: Option<&SessionActivity>,
    ) {
        self.opts.chat.apply_fields(thread_id, fields);
        self.opts.chat.set_activity(thread_id, Some(activity.clone()));
        // The stamp is compared too: a restamp with nothing else moving is exactly what a waiter on the bus needs to hear.
        let same_activity = before.is_some_and(|before| {
            before.state == activity.state
                && before.attention == activity.attention
                && before.needs_attention_at == activity.needs_attention_at
        });
        if !same_activity {
            let event = SessionActivityEvent { id: thread_id.to_owned(), activity };
            self.opts.broadcaster.publish("sessions", "session.activity", json::to_value(&event));
        }
    }

    /// `agentChat.pending`: one event per request appearing and one per it disappearing, deduped by request id across polls.
    ///
    /// The diff is against the previous poll's list rather than against the booleans: a thread can close one approval and open another between
    /// two ticks, and `has_pending_approvals` would stay `true` through both; the client would then never learn the first one was answered.
    ///
    /// Returns the new open set for the caller to store.
    fn publish_pending_transitions(
        &self,
        thread_id: &str,
        before: &IndexMap<String, AgentHostPendingRequest>,
        after: Vec<AgentHostPendingRequest>,
    ) -> IndexMap<String, AgentHostPendingRequest> {
        let next: IndexMap<_, _> = after.into_iter().map(|request| (request.request_id.clone(), request)).collect();
        for (_, request) in next.iter().filter(|(request_id, _)| !before.contains_key(*request_id)) {
            self.publish_pending(thread_id, request, true);
        }
        for (_, request) in before.iter().filter(|(request_id, _)| !next.contains_key(*request_id)) {
            self.publish_pending(thread_id, request, false);
        }
        next
    }

    fn publish_pending(&self, thread_id: &str, request: &AgentHostPendingRequest, open: bool) {
        let payload = AgentChatPendingEventPayload {
            id: thread_id.to_owned(),
            request_id: request.request_id.clone(),
            kind: match request.kind {
                AgentHostPendingRequestKind::Approval => AgentChatPendingKind::Approval,
                AgentHostPendingRequestKind::Question => AgentChatPendingKind::Question,
            },
            title: request.title.clone(),
            open,
        };
        self.opts.broadcaster.publish("sessions", "agentChat.pending", json::to_value(&payload));
    }

    /// `agentChat.turn`: one per turn transition. Nothing higher-rate rides the bus.
    fn publish_turn_transition(&self, thread_id: &str, before: Option<&LatestTurnSummary>, after: Option<&LatestTurnSummary>) {
        let Some(after) = after.filter(|after| turn_moved(before, after)) else { return };
        let payload =
            AgentChatTurnEventPayload { id: thread_id.to_owned(), turn_id: after.turn_id.clone(), state: after.state, token_usage: None };
        self.opts.broadcaster.publish("sessions", "agentChat.turn", json::to_value(&payload));
        if after.state.is_settled()
            && let Some(listener) = &self.opts.on_turn_settled
        {
            listener(thread_id);
        }
    }
}

/// What a tab says once the host has no such thread. Explicit values, never absent ones: a client merges summaries field-wise, so an absent
/// field keeps its old value there.
fn gone_thread_fields() -> AgentChatSessionSummaryFields {
    AgentChatSessionSummaryFields {
        has_pending_approvals: Some(false),
        has_pending_user_input: Some(false),
        has_actionable_proposed_plan: Some(false),
        background_liveness: Some(None),
        latest_turn: Some(None),
        chat_session_status: Some(ThreadSessionStatus::Stopped),
        goal: Some(None),
        ..Default::default()
    }
}

/// The latest turn moved between two polls: a new turn id, or the same turn in a new state. What `agentChat.turn` reports: every move, a
/// rewind's included.
fn turn_moved(before: Option<&LatestTurnSummary>, after: &LatestTurnSummary) -> bool {
    before.is_none_or(|before| before.turn_id != after.turn_id || before.state != after.state)
}

/// The latest turn settled after `since`: a settled state, with a `completed_at` later than that instant. This, not [`turn_moved`], is what
/// restamps the attention:
/// - A rewind or a history replay moves `latest_turn` onto turns that settled long ago. A rewind keeps its rows whole, and `stampHistoryTimes`
///   dates every replayed row before the thread was created.
/// - Two turns that fail before the provider names them settle with the same null id and state.
///
/// A settled turn's `completed_at` is written once and never rewritten (`applySessionStatusToTurn`), so it is the one field that says "new".
/// The settled check is load-bearing too: a running turn's `completed_at` may hold a mid-turn placeholder.
fn settled_since(turn: Option<&LatestTurnSummary>, since: i64) -> bool {
    let Some(turn) = turn.filter(|turn| turn.state.is_settled()) else { return false };
    // An unparseable stamp is NaN, and NaN is later than nothing: no restamp.
    turn.completed_at.as_deref().is_some_and(|completed_at| rt::date::parse(completed_at) > since as f64)
}

/// The last poll already showed this settle: its `completed_at` may lie between that read's start and its answer.
fn same_settled_turn(before: Option<&LatestTurnSummary>, after: Option<&LatestTurnSummary>) -> bool {
    before.is_some_and(|before| {
        before.state.is_settled() && before.completed_at.as_deref() == after.and_then(|after| after.completed_at.as_deref())
    })
}

/// The string at `key`; `None` for anything else.
fn text<'v>(row: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    row.get(key).and_then(Value::as_str)
}

/// The string at `key` when it is a date `Date.parse` reads.
fn date_text<'v>(row: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    text(row, key).filter(|value| rt::date::parse(value).is_finite())
}

/// An id of 1 to 200 characters.
fn is_id(value: &str) -> bool {
    !value.is_empty() && str16::len(value) <= 200
}

/// The `pendingRequests` half of the same body, validated row-wise. A malformed row is dropped rather than published: `agentChat.pending`
/// carries a request id a client will post an approval against, so a row without a usable one is worse than no row.
fn sanitize_pending_requests(value: &Value) -> Vec<AgentHostPendingRequest> {
    let Some(rows) = value.get("pendingRequests").and_then(Value::as_array) else { return Vec::new() };
    let read = |row: &Value| {
        let entry = row.as_object()?;
        Some(AgentHostPendingRequest {
            request_id: text(entry, "requestId").filter(|id| !id.is_empty())?.to_owned(),
            kind: AgentHostPendingRequestKind::from_name(text(entry, "kind")?)?,
            title: text(entry, "title").unwrap_or_default().to_owned(),
        })
    };
    rows.iter().filter_map(read).collect()
}

/// `working` or `monitoring`; an absent field reads as none.
fn has_background_liveness(fields: &AgentChatSessionSummaryFields) -> bool {
    fields.background_liveness.flatten().is_some()
}

/// The summary's `usageLimits`, or `None` when absent or malformed.
fn sanitize_usage_limits(value: &Value) -> Option<AgentHostThreadUsageLimits> {
    let row = value.get("usageLimits")?.as_object()?;
    let observed_at = date_text(row, "observedAt")?.to_owned();
    let home = AccountHomeKind::from_name(text(row, "home")?)?;
    let account_id = text(row, "accountId")?.to_owned();
    let window = |window: &Value| {
        // Passed on as it came once its id, kind and percentage are there.
        window.get("usedPercent").and_then(Value::as_f64)?;
        json::get_str(window, &["id"]).and(json::get_str(window, &["kind"]))?;
        ProviderUsageWindow::from_json(window).ok()
    };
    let windows = row.get("windows")?.as_array()?.iter().filter_map(window).collect();
    Some(AgentHostThreadUsageLimits { observed_at, home, account_id, windows })
}

/// The summary's `usageLimit`: `None` when the host does not send the field (older host), `Some(None)` when it says the thread is not limited
/// (or sent a malformed notice, which is dropped, never trusted: the recovery would schedule a resume on it), else the notice.
pub fn sanitize_usage_limit_notice(value: &Value) -> Option<Option<ThreadUsageLimitNotice>> {
    Some(value.as_object()?.get("usageLimit")?.as_object().and_then(read_usage_limit_notice))
}

fn read_usage_limit_notice(row: &Map<String, Value>) -> Option<ThreadUsageLimitNotice> {
    let activity_id = text(row, "activityId").filter(|id| is_id(id))?.to_owned();
    let turn_id = match row.get("turnId")? {
        Value::Null => None,
        turn_id => Some(turn_id.as_str().filter(|id| is_id(id))?.to_owned()),
    };
    let at = date_text(row, "at")?.to_owned();
    // A kind this build does not know (a newer host's) is not acted on as a usage limit.
    let kind = match row.get("kind") {
        None => None,
        Some(kind) => Some(kind.as_str().and_then(UsageLimitKind::from_name)?),
    };
    Some(ThreadUsageLimitNotice {
        activity_id,
        turn_id,
        resets_at: date_text(row, "resetsAt").map(str::to_owned),
        message: text(row, "message").map(|message| str16::slice(message, 0, 500).into_owned()).unwrap_or_default(),
        at,
        parked: row.get("parked") == Some(&Value::Bool(true)),
        kind,
    })
}

/// `AgentHostThreadSummary::idle_compaction`, validated field-wise: `None` from a host older than the field, `Some(None)` for none or a
/// malformed one (nothing is scheduled on a guess).
pub fn sanitize_idle_compaction_candidate(value: &Value) -> Option<Option<IdleCompactionCandidate>> {
    Some(value.as_object()?.get("idleCompaction")?.as_object().and_then(read_idle_compaction_candidate))
}

fn read_idle_compaction_candidate(row: &Map<String, Value>) -> Option<IdleCompactionCandidate> {
    let number = |key: &str| row.get(key).and_then(Value::as_f64);
    Some(IdleCompactionCandidate {
        turn_id: text(row, "turnId").filter(|id| is_id(id))?.to_owned(),
        used_tokens: number("usedTokens").filter(|tokens| *tokens >= 0.0)? as i64,
        prompt_cache_expires_at: date_text(row, "promptCacheExpiresAt")?.to_owned(),
        prompt_cache_ttl_ms: number("promptCacheTtlMs").filter(|ttl| *ttl > 0.0).map(|ttl| ttl as i64),
    })
}

/// Keep only the seven fields (added `goal`), each only when it has the right shape.
///
/// This is another process's JSON reaching typed code, so it goes through field-wise validation with a fallback exactly as AGENTS.md requires
/// of every persisted/adapter load: a field written by a newer host with an unexpected type is dropped rather than trusted, because the ladder
/// branches on it.
fn sanitize_fields(value: &Value) -> AgentChatSessionSummaryFields {
    let Some(row) = value.as_object() else { return AgentChatSessionSummaryFields::default() };
    let flag = |key: &str| row.get(key).and_then(Value::as_bool);
    // `null` clears the field; anything `read` refuses leaves it out.
    fn nullable<T>(value: Option<&Value>, read: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
        match value? {
            Value::Null => Some(None),
            value => read(value).map(Some),
        }
    }
    AgentChatSessionSummaryFields {
        has_pending_approvals: flag("hasPendingApprovals"),
        has_pending_user_input: flag("hasPendingUserInput"),
        has_actionable_proposed_plan: flag("hasActionableProposedPlan"),
        background_liveness: nullable(row.get("backgroundLiveness"), |value| BackgroundLiveness::from_name(value.as_str()?)),
        latest_turn: nullable(row.get("latestTurn"), |value| {
            let turn = value.as_object()?;
            Some(LatestTurnSummary {
                turn_id: text(turn, "turnId").map(str::to_owned),
                // MEMBERSHIP, not just type: a bogus `state` read as *not settled* would keep `on_turn_settled` from ever firing, and the
                // version drain-restart would stall a deploy's handover with no diagnostic at all.
                state: TurnState::from_name(text(turn, "state")?)?,
                started_at: text(turn, "startedAt").map(str::to_owned),
                completed_at: text(turn, "completedAt").map(str::to_owned),
                origin: rt::Origin::new(),
            })
        }),
        chat_session_status: text(row, "chatSessionStatus").and_then(ThreadSessionStatus::from_name),
        goal: nullable(row.get("goal"), sanitize_goal),
        // A delegated child's model and latest word (`delegation.rs`), read field-wise like the rest.
        delegate_view: nullable(row.get("delegateView"), parse_delegate_view),
    }
}

/// The goal, or `None` when the host sent none that the ladder can trust: the objective must be a non-empty string and the
/// status one of `AGENT_GOAL_STATUSES`. `continuing` falls back to `false`, the pre-goal behaviour: a "finished" that turns out early is
/// recoverable, a tab that reads as working forever is not.
fn sanitize_goal(value: &Value) -> Option<AgentChatGoalSummary> {
    let goal = value.as_object()?;
    Some(AgentChatGoalSummary {
        objective: text(goal, "objective").filter(|objective| !objective.is_empty())?.to_owned(),
        status: AgentGoalStatus::from_name(text(goal, "status")?)?,
        continuing: goal.get("continuing") == Some(&Value::Bool(true)),
    })
}

#[cfg(test)]
#[path = "summary_test.rs"]
mod summary_test;
