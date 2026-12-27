//! Port of apps/daemon/src/agent-host/orchestration/orchestrator.ts
//!
//! Agent host: orchestration (spec §3.1, §3.3, §3.4, §4.1 rules, §5.5, §6.2, §6.3).
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/Layers/OrchestrationEngine.ts` (the serial command queue, the receipt-first check,
//! append + project + receipt in one step and publication strictly after commit), `apps/server/src/orchestration/decider.ts` (each command's
//! invariants and the event it decides to) and `apps/server/src/orchestration/Layers/ProviderCommandReactor.ts` (session ensure/restart,
//! steering, the settle-then-interrupt order, the compaction queue and the `provider.*.failed` activities).
//!
//! Two differences from T3, both deliberate:
//! - the command queue is **per thread**, not one global worker fiber: one slow provider must not stall every other tab (§3.1);
//! - a command's provider side effect runs on a second per-thread queue after the receipt has landed, because §6.2 requires `/turn` to answer as
//!   soon as the command is recorded and a provider-side failure to surface as a timeline row rather than an HTTP error.
//!
//! TS's one closure is [`state::Core`]: its variables are the fields, its inner functions are methods, split by concern over the submodules. Rules
//! the split relies on:
//! - every method takes `self: &Rc<Self>` and a runtime as `&Rc<ThreadRuntime>`; no `RefCell` borrow of either outlives a statement that awaits
//!   or calls out (an adapter, a store, a subscriber, an option);
//! - a TS `async` function is an `async fn` when its callers await it, and answers a [`Promise`] (it has started) when they may not. To start an
//!   `async fn` without awaiting it: `rt::spawn` with clones of the `Rc`s;
//! - what the closure held strongly forever and points back at it (the liveness probe, the retirement's seams, timers) holds a `Weak<Core>`.
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{
    AppendableDomainEvent, CheckpointService, Ingestion, LivenessRegistry, ProviderRefreshInput, ProviderSnapshotRegistry,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, AgentAdapter, RecycleIdleServersResult};
use orq_agent_host_index_1::agent_host::index::ThreadIndex;
use orq_agent_host_index_1::agent_host::server::extra_routes::AgentHostThreadSummary;
use orq_agent_host_index_1::agent_host::server::stream::{HistoryImportListener, ThreadEventsListener};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionThreadContext, PlaceholderCheckpoint};
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::ForkHandoffStore;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::FetchLaunchProfile;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{Clock, IdGen};
use orq_agent_host_orchestration_3::agent_host::orchestration::provider_snapshots::{DetailedRefresh, ManagedProviderSnapshotRegistry};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{EnterThreadOptions, ThreadExit, ThreadOwnership};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AgentHostBackgroundTask, AgentHostPendingWake, AppendThreadNoticeRequest, CreateHostThreadRequest, ForkHostThreadRequest, ForkHostThreadResponse,
    HostThreadCatalogResponse, SetThreadIdentityRequest, SetThreadIdentityResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, AgentChatCommandName, AgentRowsFrame, AgentRowsMode, CommandReceiptResponse, McpAppOperation,
    ProviderSnapshot, RefreshProviderResponse, RuntimeEvent, ThreadHead, ThreadHeadQuery, ThreadHeadResponse, ThreadHistoryPage, ThreadHistoryQuery,
    ThreadItem, ThreadItemOutputResponse, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse, ThreadPromptTextResponse, ThreadPromptsQuery,
    ThreadPromptsResponse, ThreadReadResponse, ThreadReadWindow, ThreadSearchQuery, ThreadSearchResponse, TurnDiffResponse,
};
use rt::events::Subscription;
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

mod commands;
mod commit;
mod continuation;
mod create;
mod effects;
mod goals;
mod handover;
mod history;
mod identity;
mod ingest;
mod load;
mod reads;
mod reconcile;
mod session;
mod state;

// Dependencies

/// The snapshot registry, plus what only the host's own has. TS makes the members optional: each has the default "a registry without it", which a
/// test's registry keeps. [`ManagedProviderSnapshotRegistry`] has them all.
pub trait HostProviderSnapshotRegistry: ProviderSnapshotRegistry {
    /// §7.7: an `auth.status {error}` from a turn must reach the snapshot.
    fn apply_auth_status(&self, _adapter_id: AgentAdapterId, _event: &RuntimeEvent) {}
    /// Monotonic; lets the daemon notice a host-triggered change (§6.4).
    fn change_count(&self) -> i64 {
        0
    }
    /// A refresh that also says whether anything changed. `None` from a registry without it: the caller then compares what
    /// [`ProviderSnapshotRegistry::refresh`] answers with the snapshot before it, by identity.
    fn refresh_detailed(&self, _adapter_id: AgentAdapterId, _input: ProviderRefreshInput) -> Option<Promise<Result<DetailedRefresh>>> {
        None
    }
}
impl HostProviderSnapshotRegistry for ManagedProviderSnapshotRegistry {
    fn apply_auth_status(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        ManagedProviderSnapshotRegistry::apply_auth_status(self, adapter_id, event);
    }
    fn change_count(&self) -> i64 {
        ManagedProviderSnapshotRegistry::change_count(self)
    }
    fn refresh_detailed(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Option<Promise<Result<DetailedRefresh>>> {
        Some(ManagedProviderSnapshotRegistry::refresh_detailed(self, adapter_id, input))
    }
}

/// TS's `HostThreadStore`: the store plus the members beyond the `ThreadStore` seam, each optional there and defaulted here. Used as
/// `Rc<dyn HostThreadStore>`.
pub use orq_agent_host_store_1::agent_host::store::AgentThreadStore as HostThreadStore;

/// The host's adapters by id. Shared and filled later: `main` hands the map in empty and registers each adapter before the gate opens.
pub type AgentAdapters = Rc<RefCell<IndexMap<AgentAdapterId, Rc<dyn AgentAdapter>>>>;

/// How one thread read is projected ([`Orchestrator::read_thread`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadReadOptions {
    /// `?window=recent`: a snapshot keeps the latest turns whole, the rest is load older (`wire_window`).
    pub window: Option<ThreadReadWindow>,
    /// `?agentRows=on-demand`: a snapshot then leaves out the settled agents' on-demand rows.
    pub agent_rows: Option<AgentRowsMode>,
}

/// What [`OrchestratorOptions::resolve_home`] is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveHomeInput {
    /// So the resolver can consult that thread's §6.1 `home_path`.
    pub thread_id: String,
    pub adapter: AgentAdapterId,
    pub ref_id: String,
    pub account_id: String,
    pub home: AccountHomeKind,
}

/// What [`OrchestratorOptions::on_turn_ended`] is told.
#[derive(Clone, Debug)]
pub struct TurnEndedInput {
    pub thread_id: String,
    pub adapter: AgentAdapterId,
    pub cwd: String,
    pub launch: Option<Rc<ThreadLaunchConfig>>,
    pub resume_cursor: Option<Value>,
}

/// What [`OrchestratorOptions::on_turn_started`] is told.
#[derive(Clone, Debug)]
pub struct TurnStartedInput {
    pub thread_id: String,
    pub launch: Option<Rc<ThreadLaunchConfig>>,
}

/// Session-tool secrets (design 2026-10-14 §5, `session_tools/secret_redaction`) beyond ingestion's.
pub trait OrchestratorSecrets {
    /// A fork's child is masked with its parent's values. Called before the child's history replay.
    fn link(&self, thread_id: &str, parent_thread_id: &str);
    /// An MCP App's proxied answer, masked before it leaves for the client.
    fn mask_value(&self, thread_id: &str, value: Value) -> Value;
}

/// A question about a project path or a thread id. TS lets it answer at once or later, and fail.
pub type AsyncPredicate = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<bool>>>;

/// [`create_orchestrator`]'s input.
#[derive(Clone)]
pub struct OrchestratorOptions {
    pub store: Rc<dyn HostThreadStore>,
    pub ingestion: Rc<dyn Ingestion>,
    pub checkpoints: Rc<dyn CheckpointService>,
    pub liveness: Rc<dyn LivenessRegistry>,
    pub snapshots: Rc<dyn HostProviderSnapshotRegistry>,
    /// Acquired before the command gate opens (§3.1).
    pub adapters: AgentAdapters,
    pub logger: Rc<dyn AdapterLogger>,
    pub host_instance_id: String,
    /// Registry id (`claude`, `codex`, …) → adapter id, from the catalog.
    pub adapter_for_ref_id: Rc<dyn Fn(&str) -> Option<AgentAdapterId>>,
    /// Absolute home dir for a thread's account (§3.1). Host-side only.
    pub resolve_home: Rc<dyn Fn(ResolveHomeInput) -> LocalBoxFuture<'static, Result<AccountHome>>>,
    /// §3.3: whether the project (by path) continues its chats after a restart: per project over a host-wide default that is **on** (spec
    /// 2026-11-01 R1).
    pub continuation_enabled: Option<AsyncPredicate>,
    /// A tab (by thread id) the user closed: settled on the next boot, never continued (§3.3).
    pub is_thread_closed: Option<AsyncPredicate>,
    /// Where the §6.1 `launch_env`/`unset_env`/`home_path` are kept. The daemon sends them once, at create; a session may be started much later by
    /// lazy recovery or by the reconcile, so they must survive a host restart.
    pub launch_configs: Rc<dyn LaunchConfigStore>,
    /// Where a transcript-handoff fork's conversation waits for the child's first message (`fork-handoff.json`, spec 2026-10-14 §6). `None`: in
    /// memory (tests).
    pub fork_handoffs: Option<Rc<dyn ForkHandoffStore>>,
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// `None`: random UUIDs.
    pub ids: Option<Rc<dyn IdGen>>,
    /// The host-wide thread index (design 2026-09-23, C): a disposable cache of turn boundaries and full text, fed from `commit` strictly after the
    /// log. `None` or not `available()`: history answers 503 `INDEX_UNAVAILABLE`, search answers `indexed: false`, and nothing else changes.
    pub index: Option<Rc<dyn ThreadIndex>>,
    /// Told (the thread id) whenever the host interrupts a thread's turn, on the user's Stop or by the stall watchdog, just before the adapter is:
    /// the session tools' calls that turn was waiting on are aborted with it (design 2026-10-14 §1.1).
    pub on_turn_interrupt: Option<Rc<dyn Fn(&str)>>,
    /// Unified MCP design 2026-10-15 §9.3: true when the thread's live provider session advertises another session-tool list than the daemon last
    /// pushed for the thread, and its provider cannot take it in-session (`needs_restart`). The ensure step then restarts it with resume, only when
    /// no turn is running (a steer never restarts), so the change lands at the thread's next idle point.
    pub session_tools_stale: Option<Rc<dyn Fn(&str) -> bool>>,
    /// The user's autocompact limits for one adapter's models (`AgentPrefs.autoCompactLimits`), read at every ensure so a change reaches a live chat
    /// at its next idle send.
    pub auto_compact_limits: Option<Rc<dyn Fn(AgentAdapterId) -> LocalBoxFuture<'static, Result<IndexMap<String, i64>>>>>,
    /// boxes (spec 2026-10-19 §8.3, §8.5): a live (not replayed) turn of a thread ended. A box thread mirrors its provider transcript back and
    /// closes the turn's config-change set. Called after the turn-end capture is queued; fire-and-forget. A failure is logged.
    pub on_turn_ended: Option<Rc<dyn Fn(TurnEndedInput) -> Result<()>>>,
    /// boxes (spec 2026-10-19 §8.3): a live (not replayed) turn of a thread started, one the host dispatched or the provider's own. A box thread
    /// marks it in the daemon's config sync, so the box changes the turn makes wait for its [`Self::on_turn_ended`]. Fire-and-forget. A failure is
    /// logged.
    pub on_turn_started: Option<Rc<dyn Fn(TurnStartedInput) -> Result<()>>>,
    /// A thread was deleted (after everything of it is freed): per-thread state elsewhere goes too.
    pub on_thread_deleted: Option<Rc<dyn Fn(&str)>>,
    /// Agent Profiles (spec 2026-10-18 §5.6, §6.5): the daemon's current launch for a profile thread, asked before every provider-session start
    /// (`launch_profile`). `None` (tests, a host built without it): every start reads as "daemon unavailable" and launches from the persisted
    /// profile only if its manifest still validates.
    pub launch_profile: Option<FetchLaunchProfile>,
    pub secrets: Option<Rc<dyn OrchestratorSecrets>>,
    /// Host updates (spec 2026-11-01 P2.3, `ownership`): which threads this host owns: the boot's foreign threads, and while retiring its owned set.
    /// `None`: it owns every thread.
    pub ownership: Option<Rc<ThreadOwnership>>,
    /// Host updates (P2.3 R19): a thread was released to the next host; its open streams end. A failure is logged.
    pub on_thread_released: Option<Rc<dyn Fn(&str) -> Result<()>>>,
    /// Host updates (P2.3 R17, P2.5 I4): stop the provider processes another host may have left for a thread this host is adopting
    /// (`stop_thread_provider_groups`), before anything resumes it. `None`: nothing is looked for (tests).
    pub stop_foreign_provider_processes: Option<Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<()>>>>,
}

/// One stream's listeners ([`Orchestrator::subscribe`]).
#[derive(Clone)]
pub struct ThreadSubscription {
    /// Stamped events, in order, exactly as they were persisted.
    pub on_events: ThreadEventsListener,
    /// Where a resumed conversation's history replay stands. Told at once on subscribing while one runs, then on every change; never persisted.
    pub on_history_import: Option<HistoryImportListener>,
}
impl ThreadSubscription {
    /// Events only.
    pub fn new(on_events: ThreadEventsListener) -> Self {
        Self { on_events, on_history_import: None }
    }
}

/// [`Orchestrator::update_thread`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateThreadInput {
    pub title: Option<String>,
    /// A client auto-seeded title (§7.7): it is written like any other, but leaves the thread's `title_manual` false so a provider retitle may still
    /// replace it (§5.1). Only a title the USER typed is manual.
    pub seed: bool,
}

/// [`Orchestrator::read_turn_diff`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnDiffOptions {
    pub ignore_whitespace: Option<bool>,
}

/// The orchestrator [`create_orchestrator`] makes, used as `Rc<dyn Orchestrator>`.
///
/// **Calls start at once**, as TS's do: a method that answers a [`Promise`] has done everything up to its first wait when it returns (a command has its
/// place in the queue), and runs to its end whether or not the promise is awaited. Failures the routes map are `AgentChatCommandError`s.
///
/// An owner that the orchestrator itself is handed (`ingestion`'s sink, `resolve_home`) must hold a `Weak<dyn Orchestrator>`.
pub trait Orchestrator {
    /// Settles when the gate opens; fails with the startup error (§3.1).
    fn ready(&self) -> Promise<Result<()>>;
    /// Opens the gate, runs what waits on it, then starts the goal resumes the reconcile collected (goals §5.5). Idempotent.
    fn open_gate(&self);
    /// Startup failed: every queued and later call fails with `error`.
    fn fail_gate(&self, error: Error);
    /// [`when_ready`](dyn Orchestrator::when_ready) for a task that keeps its own answer.
    fn run_when_ready(&self, task: Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>) -> Promise<Result<()>>;

    /// `POST /threads` (§6.1). A repeat for a thread that exists answers its head.
    fn create_thread(&self, request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>>;
    /// Thread lineage (spec 2026-10-14 §6): `POST /threads/:parentId/fork`.
    fn fork_thread(&self, parent_thread_id: &str, request: ForkHostThreadRequest) -> Promise<Result<ForkHostThreadResponse>>;
    /// `PUT /threads/:id`: a rename.
    fn update_thread(&self, thread_id: &str, input: UpdateThreadInput) -> Promise<Result<CommandReceiptResponse>>;
    /// §3.4's account switch, and the Agent Profile switch (spec 2026-10-18 §5.3), applied on the thread's next message.
    ///
    /// Serialised on the thread's own command queue and receipt-tracked by `command_id`, exactly like a §6.2 command, but it starts **no** session:
    /// the ensure step on the next `/turn` sees the changed `account_key` (reason `"account"`) or `profile_key` (reason `"profile"`), restarts and
    /// carries the resume cursor.
    fn set_identity(&self, thread_id: &str, request: SetThreadIdentityRequest) -> Promise<Result<SetThreadIdentityResponse>>;
    /// `POST /threads/:id/notice`: one `runtime.warning` row the daemon writes on the thread's timeline (a busy account switch that failed after
    /// stopping the work). Receipt-tracked by `command_id` on the thread's command queue; starts nothing.
    fn append_notice(&self, thread_id: &str, request: AppendThreadNoticeRequest) -> Promise<Result<CommandReceiptResponse>>;
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>>;

    /// One §6.2 command. `body` is the request body as it came; it is validated here.
    fn command(&self, thread_id: &str, name: AgentChatCommandName, body: Value) -> Promise<Result<CommandReceiptResponse>>;

    /// The §6.3 read: a snapshot, or the events after `after_seq` when the server decides a replay fits. With [`ThreadReadOptions::window`], asked for
    /// by a client on the stream or on `GET …/thread`, a snapshot keeps only the latest turns whole and leaves the settled turns before them to
    /// [`Self::read_history`]; with [`ThreadReadOptions::agent_rows`] it then leaves out the settled agents' on-demand rows
    /// (`omit_on_demand_agent_rows`). Both are steps of the projection, in that order; a replay is the same either way.
    fn read_thread(&self, thread_id: &str, after_seq: Option<i64>, options: ThreadReadOptions) -> Promise<Result<ThreadReadResponse>>;
    /// The `agent-rows` frame of `agent_ids` over the thread's fold as it stands NOW (`agent_rows_frame_of`), or `None` for a thread this host has
    /// not loaded. Synchronous on purpose: an open stream writes it in the same step it builds it, so every event at or below its `seq` has already
    /// been offered to that stream (`stream`).
    fn agent_rows_frame(&self, thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame>;
    /// The thread's head (`thread_head_of`) from the in-memory fold: the same answer the daemon derives from a snapshot at the same `seq`, without
    /// serialising the retained window.
    fn read_thread_head(&self, thread_id: &str, query: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>>;
    /// A page of turns OLDER than the retained window (design 2026-09-23, C): their turn rows from the index, their items folded from exactly the log
    /// bytes they span. Fails with `INDEX_UNAVAILABLE` (503) without a usable index.
    fn read_history(&self, thread_id: &str, query: ThreadHistoryQuery) -> Promise<Result<ThreadHistoryPage>>;
    /// Full-text search over every indexed thread; `indexed: false` without an index.
    fn search_threads(&self, query: ThreadSearchQuery) -> ThreadSearchResponse;
    /// The thread's own prompts, newest first, read from the index: the whole thread, not the retained window (the right rail's History), and only
    /// once the index holds all of it. `indexed: false, catching_up: true` while it catches up; `indexed: false` without a usable index, or for a
    /// thread it will not catch up before the host restarts; fails with `INDEX_UNAVAILABLE` (503) when a read failed.
    fn read_prompts(&self, thread_id: &str, query: ThreadPromptsQuery) -> Promise<Result<ThreadPromptsResponse>>;
    /// What the thread's LIVE session loaded (`AgentAdapter::session_catalog`): `live: false` when there is no live session, its adapter has no such
    /// read, or the read failed or timed out. Fails with `THREAD_NOT_FOUND` for a thread that does not exist. Never starts a session.
    fn read_catalog(&self, thread_id: &str) -> Promise<Result<HostThreadCatalogResponse>>;
    /// One of those prompts' whole normalised text; `None` when the index holds the whole thread and this is not one of its prompts. Fails with
    /// `INDEX_UNAVAILABLE` (503) whenever the index cannot say.
    fn read_prompt_text(&self, thread_id: &str, message_id: &str) -> Promise<Result<Option<ThreadPromptTextResponse>>>;
    /// One item with its full payload, or `None`.
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>>;
    /// `POST …/mcp-apps/:operation` (spec 2026-10-14 §3): one request of the MCP App a completed tool row of this thread carries, through the
    /// thread's live provider session (`mcp_apps`).
    fn mcp_app_request(&self, thread_id: &str, operation: McpAppOperation, body: Value) -> Promise<Result<Value>>;
    /// `GET …/items/:itemId/output`: the streamed output of the tool call the item belongs to, joined from the log; `None` when the item names no
    /// call.
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>>;
    /// `GET …/items/:itemId/output?offset=&maxBytes=`: one UTF-8 window of that join; `None` when the item names no call.
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>>;
    /// The files diff of one turn; `None` for a turn the thread has no checkpoint of.
    fn read_turn_diff(&self, thread_id: &str, turn_count: i64, options: TurnDiffOptions) -> Promise<Result<Option<TurnDiffResponse>>>;
    /// `GET …/summary` (§6.4); `None` for a thread not loaded.
    fn summary(&self, thread_id: &str) -> Option<AgentHostThreadSummary>;

    /// Tells `subscription` every event committed from here on. [`Subscription::off`] ends it; dropping it does not.
    fn subscribe(&self, thread_id: &str, subscription: ThreadSubscription) -> Promise<Result<Subscription>>;

    fn providers(&self) -> Vec<Rc<ProviderSnapshot>>;
    /// Monotonic counter of snapshot changes. The daemon polls it to publish `agent.providers.changed` for a change the HOST noticed on its own (a CLI
    /// upgraded underneath it, a login gone stale), which no client request would otherwise reveal.
    fn providers_change_count(&self) -> i64;
    fn refresh_provider(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<RefreshProviderResponse>>;

    /// `GET /health`: the drain-restart of §3.1 waits on [`Self::active_turn_thread_ids`] AND [`Self::background_work_thread_ids`]: a subagent fleet or
    /// a background shell that outlives its turn is work a host restart would kill.
    fn live_thread_ids(&self) -> Vec<String>;
    fn active_turn_thread_ids(&self) -> Vec<String>;
    fn background_work_thread_ids(&self) -> Vec<String>;
    /// `GET /health` `pendingWakes`: every thread whose background task finished after its last turn settled, on a provider that is about to start a
    /// turn by itself for it, with no turn started since (`ThreadHead::pending_wake`, `pending_wake`). The drain waits on these too.
    fn pending_wakes(&self) -> Vec<AgentHostPendingWake>;
    /// `GET /health` `backgroundTasks`: every live background task, for the pending-restart view.
    fn background_tasks(&self) -> Vec<AgentHostBackgroundTask>;
    /// The host's teardown begins (`main`'s `stop`, before any adapter is stopped): background work the teardown stops from here on is named in the
    /// chat by [`Self::stop`], since no process is left to say so. Idempotent.
    fn begin_teardown(&self);

    /// Goals §5.7, `POST /goals/hold`: a deploy's drain is waiting. Renews the hold lease to `GOAL_HOLD_LEASE_MS` from now and, once continuing goals
    /// are all that is left in the drain's way, pauses every continuing goal between its turns, marked so the next host resumes it (or this one, when
    /// the lease runs out). While other work is in the way it holds nothing new, and lets go of a held goal that has sat idle behind that work for
    /// `GOAL_HOLD_IDLE_MS`. Answers every thread held after the request.
    fn hold_continuing_goals(&self) -> Promise<Result<Vec<String>>>;
    /// Goals §5.7, `POST /goals/resume-sessions`: the other half of a legacy handover. The daemon stopped these Codex threads' sessions at a turn
    /// boundary on a host from before the goal hold, which cannot pause a goal, so a deploy could go ahead, their goals still active in Codex's own
    /// store. Each is marked as a §5.5 handover marks a continuing goal (`resume_goal_after_restart`) and its session resumed after the gate WITHOUT a
    /// turn: Codex continues the goal by itself. Answers the threads it took; a thread this host does not know, or one deleted, is skipped.
    fn resume_goal_sessions_after_handover(&self, thread_ids: &[String]) -> Promise<Result<Vec<String>>>;

    /// Agent profile §4.8, `POST /opencode/recycle-idle`: the OpenCode adapter's `recycle_idle_servers`, or nothing recycled when no adapter serves it.
    fn recycle_idle_open_code_servers(&self, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>>;
    /// Unified MCP §12.1: a thread's provider session started with its MCP denials degraded (the daemon could not be asked and nothing is known for its
    /// launch): one `runtime.warning` row, so it is never silent. Fire and forget; a thread not loaded is skipped.
    fn note_session_tools_warning(&self, thread_id: &str, detail: &str);

    /// Host updates (spec 2026-11-01 P2.3 R18, `retire`): `POST /retire`: keep the threads with live work, release every other one, refuse new threads.
    /// Answers the owned set; repeatable.
    fn retire(&self) -> Promise<Result<Vec<String>>>;
    /// P2.3 R21, `POST /unretire`: every released thread is served here again. Answers the threads taken back and kept.
    fn unretire(&self) -> Promise<Result<Vec<String>>>;
    /// P2.3 R17, `POST /threads/:id/adopt`: a foreign thread brought in exactly as the boot brings in a thread from a stopped host, then its index
    /// caught up. False when it was not foreign. Idempotent; a repeat waits for the adoption in flight.
    fn adopt_thread(&self, thread_id: &str) -> Promise<Result<bool>>;
    /// P2.3 R20: while retiring, the threads still owned; else `None`.
    fn owned_thread_ids(&self) -> Option<Vec<String>>;
    /// True between `/retire` and `/unretire`.
    fn is_retiring(&self) -> bool;
    /// P2.3 R16, R19: the gate of one thread-scoped request ([`ThreadOwnership::enter`]): 409 `THREAD_NOT_OWNED` for a thread this host does not own;
    /// else counted in flight until the returned exit runs.
    fn enter_thread(&self, thread_id: &str, options: EnterThreadOptions) -> Promise<Result<ThreadExit>>;

    /// §3.3 step 1, for an intentional stop. Returns the threads it marked.
    fn mark_threads_for_continuation(&self) -> Promise<Result<Vec<String>>>;
    fn clear_continuation_markers(&self, thread_ids: &[String]) -> Promise<Result<()>>;

    /// §3.3, run before the gate opens. Never fails.
    fn reconcile(&self) -> Promise<()>;
    /// Consume one adapter's event stream until it ends or the host stops. Started once per adapter at startup. Never fails.
    fn consume(&self, adapter: Rc<dyn AgentAdapter>) -> Promise<()>;
    /// Flush every queue: the drain seam tests wait on instead of sleeping (§9).
    fn drain(&self) -> Promise<Result<()>>;
    /// Idempotent: a second caller waits for the first.
    fn stop(&self) -> Promise<Result<()>>;
    /// `IngestionOptions::thread_context` (§5.1 title rule, §3.3 restart): the head's session state, plus whether the user renamed the thread. Its
    /// `adapter` is never set here.
    fn thread_context(&self, thread_id: &str) -> Option<IngestionThreadContext>;
    /// `IngestionOptions::placeholder_checkpoint` (§5.4): the turn count a `turn.diff.updated` placeholder would take, or `None` when there is no git
    /// repo, a real checkpoint already covers the turn, or the turn is not the running one.
    fn placeholder_checkpoint(&self, thread_id: &str, turn_id: &str) -> Option<PlaceholderCheckpoint>;
    /// `IngestionOptions::on_account_event` (§5.1): `auth.status` and `account.rate-limits.updated` are not thread facts, they update the provider
    /// snapshot. The adapter is resolved from the thread's head.
    fn on_account_event(&self, event: &RuntimeEvent);
    /// The adapter serving a thread, or `None` when it is not loaded.
    fn adapter_for_thread(&self, thread_id: &str) -> Option<AgentAdapterId>;
    /// The §6.1 launcher env for a loaded thread. `main` reads it when it builds a provider child's environment (§3.1).
    fn launch_config(&self, thread_id: &str) -> Option<Rc<ThreadLaunchConfig>>;
    /// Agent Profiles, `GET /profiles/leases`: the prepared directories of every live provider session and every session start in flight (spec
    /// 2026-10-18 §6.5): what the daemon's GC must never delete. Deduplicated.
    fn profile_leases(&self) -> Vec<String>;
    /// The launcher env of a loaded thread in this project or working directory.
    ///
    /// OpenCode runs **one server per project**, shared by its threads (§3.2), so the child that needs the env belongs to no single thread. Every
    /// thread of one project launches from the same registry entry, so any of their configs is the right one; the newest is used so a re-created tab
    /// wins.
    fn launch_config_for_cwd(&self, cwd: &str) -> Option<Rc<ThreadLaunchConfig>>;
    /// Where `create_ingestion`'s sink delivers translated domain events (§5.1). They are appended through the store, in order, on the thread's own
    /// command queue, so an ingestion append can never interleave with a command's.
    fn ingestion_sink(&self, thread_id: &str, events: Vec<AppendableDomainEvent>) -> Promise<Result<()>>;
}

impl dyn Orchestrator {
    /// Queue until the gate opens, then run in arrival order (§3.1). Once it is open, `task` runs at once.
    pub fn when_ready<T, F>(&self, task: impl FnOnce() -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let answer: Rc<RefCell<Option<T>>> = Rc::default();
        let kept = answer.clone();
        let done = self.run_when_ready(Box::new(move || {
            let running = task();
            Box::pin(async move {
                let value = running.await?;
                *kept.borrow_mut() = Some(value);
                Ok(())
            })
        }));
        rt::spawn(async move {
            done.await?;
            let value = answer.borrow_mut().take();
            value.ok_or_else(|| Error::new("agent-host: the queued task left no answer"))
        })
    }
}

/// The host's orchestrator, its gate shut. Nothing is read or written before a call.
pub fn create_orchestrator(options: OrchestratorOptions) -> Rc<dyn Orchestrator> {
    state::Core::new(options)
}

impl Orchestrator for state::Core {
    fn ready(&self) -> Promise<Result<()>> {
        self.gate.promise()
    }
    fn open_gate(&self) {
        self.rc().open_gate();
    }
    fn fail_gate(&self, error: Error) {
        self.gate.reject(error);
    }
    fn run_when_ready(&self, task: Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>) -> Promise<Result<()>> {
        self.rc().when_ready(task)
    }
    fn create_thread(&self, request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>> {
        self.rc().create_thread(request)
    }
    fn fork_thread(&self, parent_thread_id: &str, request: ForkHostThreadRequest) -> Promise<Result<ForkHostThreadResponse>> {
        self.rc().fork_thread(parent_thread_id, request)
    }
    fn update_thread(&self, thread_id: &str, input: UpdateThreadInput) -> Promise<Result<CommandReceiptResponse>> {
        self.rc().update_thread(thread_id, input)
    }
    fn set_identity(&self, thread_id: &str, request: SetThreadIdentityRequest) -> Promise<Result<SetThreadIdentityResponse>> {
        self.rc().set_identity(thread_id, request)
    }
    fn append_notice(&self, thread_id: &str, request: AppendThreadNoticeRequest) -> Promise<Result<CommandReceiptResponse>> {
        self.rc().append_notice(thread_id, request)
    }
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        self.rc().delete_thread(thread_id)
    }
    fn command(&self, thread_id: &str, name: AgentChatCommandName, body: Value) -> Promise<Result<CommandReceiptResponse>> {
        self.rc().command(thread_id, name, body)
    }
    fn read_thread(&self, thread_id: &str, after_seq: Option<i64>, options: ThreadReadOptions) -> Promise<Result<ThreadReadResponse>> {
        self.rc().read_thread(thread_id, after_seq, options)
    }
    fn agent_rows_frame(&self, thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame> {
        self.rc().agent_rows_frame(thread_id, agent_ids)
    }
    fn read_thread_head(&self, thread_id: &str, query: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>> {
        self.rc().read_thread_head(thread_id, query)
    }
    fn read_history(&self, thread_id: &str, query: ThreadHistoryQuery) -> Promise<Result<ThreadHistoryPage>> {
        self.rc().read_history(thread_id, query)
    }
    fn search_threads(&self, query: ThreadSearchQuery) -> ThreadSearchResponse {
        self.rc().search_threads(query)
    }
    fn read_prompts(&self, thread_id: &str, query: ThreadPromptsQuery) -> Promise<Result<ThreadPromptsResponse>> {
        self.rc().read_prompts(thread_id, query)
    }
    fn read_catalog(&self, thread_id: &str) -> Promise<Result<HostThreadCatalogResponse>> {
        self.rc().read_catalog(thread_id)
    }
    fn read_prompt_text(&self, thread_id: &str, message_id: &str) -> Promise<Result<Option<ThreadPromptTextResponse>>> {
        self.rc().read_prompt_text(thread_id, message_id)
    }
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        self.rc().read_item(thread_id, item_id)
    }
    fn mcp_app_request(&self, thread_id: &str, operation: McpAppOperation, body: Value) -> Promise<Result<Value>> {
        self.rc().mcp_app_request(thread_id, operation, body)
    }
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        self.rc().read_tool_output(thread_id, item_id)
    }
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        self.rc().read_tool_output_window(thread_id, item_id, window)
    }
    fn read_turn_diff(&self, thread_id: &str, turn_count: i64, options: TurnDiffOptions) -> Promise<Result<Option<TurnDiffResponse>>> {
        self.rc().read_turn_diff(thread_id, turn_count, options)
    }
    fn summary(&self, thread_id: &str) -> Option<AgentHostThreadSummary> {
        self.rc().summary(thread_id)
    }
    fn subscribe(&self, thread_id: &str, subscription: ThreadSubscription) -> Promise<Result<Subscription>> {
        self.rc().subscribe(thread_id, subscription)
    }
    fn providers(&self) -> Vec<Rc<ProviderSnapshot>> {
        self.snapshots.all()
    }
    fn providers_change_count(&self) -> i64 {
        self.snapshots.change_count()
    }
    fn refresh_provider(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<RefreshProviderResponse>> {
        self.rc().refresh_provider(adapter_id, input)
    }
    fn live_thread_ids(&self) -> Vec<String> {
        self.rc().live_session_thread_ids().into_iter().collect()
    }
    fn active_turn_thread_ids(&self) -> Vec<String> {
        self.rc().active_turn_thread_ids()
    }
    fn background_work_thread_ids(&self) -> Vec<String> {
        self.rc().background_work_thread_ids()
    }
    fn pending_wakes(&self) -> Vec<AgentHostPendingWake> {
        self.rc().pending_wakes()
    }
    fn background_tasks(&self) -> Vec<AgentHostBackgroundTask> {
        self.rc().background_tasks()
    }
    fn begin_teardown(&self) {
        let now = self.clock.now_iso();
        self.teardown_started_at.borrow_mut().get_or_insert(now);
    }
    fn hold_continuing_goals(&self) -> Promise<Result<Vec<String>>> {
        self.rc().hold_continuing_goals()
    }
    fn resume_goal_sessions_after_handover(&self, thread_ids: &[String]) -> Promise<Result<Vec<String>>> {
        self.rc().resume_goal_sessions_after_handover(thread_ids)
    }
    fn recycle_idle_open_code_servers(&self, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        self.rc().recycle_idle_open_code_servers(pool_key)
    }
    fn note_session_tools_warning(&self, thread_id: &str, detail: &str) {
        self.rc().note_session_tools_warning(thread_id, detail);
    }
    fn retire(&self) -> Promise<Result<Vec<String>>> {
        self.rc().retire()
    }
    fn unretire(&self) -> Promise<Result<Vec<String>>> {
        self.rc().unretire()
    }
    fn adopt_thread(&self, thread_id: &str) -> Promise<Result<bool>> {
        self.rc().adopt_thread(thread_id)
    }
    fn owned_thread_ids(&self) -> Option<Vec<String>> {
        self.ownership.owned_thread_ids()
    }
    fn is_retiring(&self) -> bool {
        self.ownership.retiring()
    }
    fn enter_thread(&self, thread_id: &str, options: EnterThreadOptions) -> Promise<Result<ThreadExit>> {
        self.ownership.enter(thread_id, options)
    }
    fn mark_threads_for_continuation(&self) -> Promise<Result<Vec<String>>> {
        self.rc().mark_threads_for_continuation()
    }
    fn clear_continuation_markers(&self, thread_ids: &[String]) -> Promise<Result<()>> {
        self.rc().clear_continuation_markers(thread_ids)
    }
    fn reconcile(&self) -> Promise<()> {
        self.rc().reconcile()
    }
    fn consume(&self, adapter: Rc<dyn AgentAdapter>) -> Promise<()> {
        self.rc().consume(adapter)
    }
    fn drain(&self) -> Promise<Result<()>> {
        let core = self.rc();
        rt::spawn(async move { core.drain(false).await })
    }
    fn stop(&self) -> Promise<Result<()>> {
        self.rc().stop()
    }
    fn thread_context(&self, thread_id: &str) -> Option<IngestionThreadContext> {
        self.rc().thread_context(thread_id)
    }
    fn placeholder_checkpoint(&self, thread_id: &str, turn_id: &str) -> Option<PlaceholderCheckpoint> {
        self.rc().placeholder_checkpoint(thread_id, turn_id)
    }
    fn on_account_event(&self, event: &RuntimeEvent) {
        self.rc().on_account_event(event);
    }
    fn adapter_for_thread(&self, thread_id: &str) -> Option<AgentAdapterId> {
        self.rc().adapter_for_thread(thread_id)
    }
    fn launch_config(&self, thread_id: &str) -> Option<Rc<ThreadLaunchConfig>> {
        self.rc().launch_config(thread_id)
    }
    fn profile_leases(&self) -> Vec<String> {
        self.rc().profile_leases()
    }
    fn launch_config_for_cwd(&self, cwd: &str) -> Option<Rc<ThreadLaunchConfig>> {
        self.rc().launch_config_for_cwd(cwd)
    }
    fn ingestion_sink(&self, thread_id: &str, events: Vec<AppendableDomainEvent>) -> Promise<Result<()>> {
        self.rc().ingestion_sink(thread_id, events)
    }
}
