//! The orchestrator's state: [`Core`] (TS's closure variables), [`ThreadRuntime`] (one loaded thread) and the constants and small types the
//! submodules share.
use super::OrchestratorOptions;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, CheckpointService, Ingestion, LivenessRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, AgentAdapter, RollbackTarget};
use orq_agent_host_index_1::agent_host::index::ThreadIndex;
use orq_agent_host_index_1::agent_host::server::extra_routes::AgentHostThreadUsageLimits;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::{ForkHandoffStore, create_memory_fork_handoff_store};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{BuildEvent, create_event_builder};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{
    Clock, Deferred, IdGen, SerialQueue, create_deferred, create_serial_queue, system_clock, system_id_gen,
};
use orq_agent_host_orchestration_2::agent_host::orchestration::turn_watchdog::TurnWatchdog;
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::{BoundSessionShape, DesiredSessionShape};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{GuardThreadWrites, ThreadOwnership, create_thread_ownership};
use orq_agent_host_store_1::agent_host::orchestration::retire::{RetireSeams, Retirement, create_retirement};
use orq_agent_host_support_1::agent_host::host_protocol::ForkHostThreadResponse;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AttachmentRef, AutoContinue, CommandReceiptStatus, ContinueAfterRestart, CrashResumedTurn, HistoryImportProgress, ImageToolReference,
    InteractionMode, McpAppReference, ModelSelection, PendingWake, ProviderSessionBinding, ThreadFoldState, ThreadForkStrategy,
};
use orq_config_3::config_pkg::ForkHandoffRecord;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use super::{HostProviderSnapshotRegistry, HostThreadStore, ThreadSubscription};

/// How many host-closed request ids a thread remembers. An id leaves with the adapter's report of it, or when a new request reuses it; one whose
/// report never comes (an adapter that had already let go) is dropped oldest-first past this, and the worst that costs is the old second row.
pub(crate) const HOST_CLOSED_REQUESTS_LIMIT: usize = 256;

pub(crate) const HEAD_SAVE_EVENT_INTERVAL: i64 = 50;

/// Events per commit while a resumed thread's history is replayed ([`ThreadRuntime::history_buffer`]).
pub(crate) const HISTORY_IMPORT_CHUNK: usize = 500;

/// Provider history events between two `history-import` progress frames.
pub(crate) const HISTORY_IMPORT_PROGRESS_STEP: usize = 100;

/// Inside a long turn a fold snapshot is written once at least this many events AND [`FOLD_SNAPSHOT_MIN_INTERVAL_MS`] have passed since the last one;
/// every session transition writes one anyway.
pub(crate) const FOLD_SNAPSHOT_EVENT_INTERVAL: i64 = 200;

/// The time half of the in-turn gate. Serializing a big thread's state blocks the loop for ~160 ms (a 22 MiB `state.json`, measured on real logs), so a
/// subagent-heavy turn appending hundreds of events a minute must not write one every 200 events.
pub(crate) const FOLD_SNAPSHOT_MIN_INTERVAL_MS: i64 = 30_000;

/// "bounded grace window" on a queued turn start. A `pending` turn older than this on a host that is only now starting belongs to a send that
/// never happened; anything shorter would settle a turn that is merely slow to reach the provider.
pub(crate) const PENDING_TURN_GRACE_MS: i64 = 5 * 60_000;

/// Crash-safe resume: how many automatic resumes in a row one piece of work gets after unexpected host stops. A host that dies again while it
/// resumes, or during the resumed turn, counts on; past this the turn is settled instead, so a turn that keeps taking the host down never loops.
pub(crate) const MAX_CRASH_RESUME_ATTEMPTS: i64 = 2;

/// The runtime events that move the liveness registry (`liveness`'s `transition_for`).
pub(crate) const LIVENESS_EVENT_TYPES: [&str; 5] = ["task.started", "task.progress", "task.updated", "task.completed", "session.exited"];

/// The row a goal held for a deploy leaves on its timeline, the one word the user gets for why a working goal stopped between two turns. It
/// is a `goal.status` row, like a `/goal status` answer, so it carries the payload flag [`GOAL_HELD_FOR_UPDATE_KEY`] for a reader to tell the two
/// apart by.
pub(crate) const GOAL_HELD_FOR_UPDATE_SUMMARY: &str = "Goal paused for an Orquester update. It resumes by itself once the agent host has restarted.";

/// The payload key every `goal.status` row a deploy's hold writes sets to `true`: [`GOAL_HELD_FOR_UPDATE_SUMMARY`] and
/// [`GOAL_RESUME_FAILED_SUMMARY`] alike, and the provider's own words when it refuses the hold's resume. None of them answers a `/goal` the user sent,
/// which is what the MCP's wait for a `/goal` answer must not mistake them for.
pub(crate) const GOAL_HELD_FOR_UPDATE_KEY: &str = "heldForUpdate";

/// The row that takes back the hold's promise when the resume it promised did not happen (the provider failed or ran out of time, or the
/// held session could not be started again) and the goal stays paused.
pub(crate) const GOAL_RESUME_FAILED_SUMMARY: &str = "The goal could not be resumed after the update. Send /goal resume to continue it.";

/// Events that change `meta.json`'s own fields, so the head is rewritten.
pub(crate) const HEAD_WRITING_EVENTS: [&str; 6] = [
    "thread.created",
    "thread.meta-updated",
    "thread.runtime-mode-set",
    "thread.session-set",
    "thread.turn-diff-completed",
    "thread.reverted",
];

/// Provider work for a thread's effect queue ([`Core::run_effect`]).
pub(crate) type EffectTask = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

/// [`EffectTask`] of a closure: `effect(move || async move { … })`.
pub(crate) fn effect<F: Future<Output = Result<()>> + 'static>(task: impl FnOnce() -> F + 'static) -> EffectTask {
    Box::new(move || Box::pin(task()))
}

/// One `/turn` waiting for, or on its way to, the provider.
#[derive(Clone, Debug)]
pub(crate) struct QueuedTurn {
    pub message_id: String,
    pub input: String,
    pub attachments: Vec<AttachmentRef>,
    pub interaction_mode: InteractionMode,
    pub model_selection: Option<ModelSelection>,
}

/// What a Stop needs of the compaction it ends ([`Core::enqueue_stop`]).
pub(crate) struct RunningCompaction {
    /// Settles once the provider was asked to compact, or will not be.
    pub asked: rt::Deferred<()>,
    /// The Stops running beside the compaction's effect, which ends after them.
    pub stops: SerialQueue,
    pub stopped: Cell<bool>,
}

impl RunningCompaction {
    pub fn new() -> Self {
        RunningCompaction { asked: rt::Deferred::new(), stops: create_serial_queue(), stopped: Cell::new(false) }
    }
}

/// [`ThreadRuntime::log_derived`]: the two derivations a fold snapshot carries in `extras`. The default is TS's `EMPTY_LOG_DERIVED`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LogDerived {
    pub reverted_to: Option<i64>,
    pub title_manual: bool,
}

/// One loaded thread. Shared as `Rc<ThreadRuntime>`; two are the same runtime by `Rc::ptr_eq`. Every head-only field is merged back onto every
/// projected head ([`Core::with_head_only_state`]); a `Cell<bool>` among them is TS's `true | undefined`.
pub(crate) struct ThreadRuntime {
    pub id: String,
    /// Decide + append + receipt, one at a time.
    pub commands: SerialQueue,
    /// Provider work, one at a time.
    pub effects: SerialQueue,
    /// Checkpoint capture, on its own queue: git work must never sit in front
    /// of an interrupt, and a capture or diff failure never fails the turn.
    pub captures: SerialQueue,
    /// Its collections are `Rc`s, so a clone is cheap to read from across a wait, but one still alive at the next commit makes the fold copy them.
    /// `commit` takes the state out, folds and puts it back with no wait in between.
    pub state: RefCell<ThreadFoldState>,
    /// Head-only state: no domain event carries it, so it lives in `meta.json` and is merged back onto every projected head.
    pub continue_after_restart: RefCell<Option<ContinueAfterRestart>>,
    /// Crash-safe resume, head-only: the running continuation this host started after the previous host stopped unexpectedly, and how many such
    /// resumes in a row it is, so a turn that keeps taking the host down is resumed a bounded number of times.
    pub crash_resumed_turn: RefCell<Option<CrashResumedTurn>>,
    /// Head-only: a background task finished after the last turn settled and the provider has not started the turn it wakes the agent with yet
    /// (`pending_wake`), or, read off `meta.json`, one the previous host left undelivered.
    pub pending_wake: RefCell<Option<PendingWake>>,
    /// Host updates, head-only: the liveness registry holds a subagent or background command of this thread; on `meta.json`, so a
    /// host that dies with it running leaves the next boot a reason to fold the thread and revive it.
    pub background_work_live: Cell<bool>,
    /// Host updates, head-only: the automatic continues in a row (`continuation_policy`).
    pub auto_continues: RefCell<Option<Vec<AutoContinue>>>,
    /// Host updates, in memory: the turn the user's Stop asked to interrupt. A `/stop` that finds that turn still running does not mark it: the
    /// user's Stop is not undone by a restart.
    pub user_interrupted_turn_id: RefCell<Option<String>>,
    /// head-only: the handover found this thread's goal continuing, so this host resumes its provider session after the gate opens, and the
    /// summary keeps the goal `continuing` until then.
    pub resume_goal_after_restart: Cell<bool>,
    /// head-only: this thread's continuing goal is HELD for a deploy (paused between two of its turns) and owed a resume. Set by this host's
    /// hold BEFORE its pause is sent, and cleared again when the pause does not land (the thread joins [`Core::goals_held`] once it has); or read off
    /// `meta.json` for a hold the previous host handed over. The goal reads `continuing` while it is set.
    pub goal_held_for_handover: Cell<bool>,
    /// Head-only: how this fork was carried over (`fork_thread`).
    pub fork_strategy: Cell<Option<ThreadForkStrategy>>,
    /// When this host last started a provider session for the thread (epoch ms). A (re)started session is an idle point a provider continues its goal
    /// from (Codex, right after a resume), so it opens the `GOAL_CONTINUATION_GRACE_MS` window as a settled turn does.
    pub session_started_at: Cell<Option<i64>>,
    /// When this host last set a paused goal going again (epoch ms): a HELD goal it released or handed over, or the user's own `/goal
    /// resume`. A set that leaves a goal active is an idle point the provider continues from (Codex), exactly as a session start is, so it opens
    /// the same grace, and through that grace the goal reads continuing even while the fold still says `paused`, the provider's own update being on its
    /// way ([`Core::goal_just_resumed`]); a Stop in that moment still pauses it. The user's own goal action or Stop clears it.
    pub goal_resumed_at: Cell<Option<i64>>,
    /// `binding.json`: the durable provider-session binding and the AUTHORITY for the resume cursor. `None` until the thread has one; the
    /// head's cursor is the fallback for a thread written before bindings existed.
    pub binding: RefCell<Option<ProviderSessionBinding>>,
    /// `binding.json` could not be read: the thread's next touch reads it again.
    pub binding_unread: Cell<bool>,
    pub events_since_head_save: Cell<i64>,
    /// Events committed since the last fold snapshot (`state.json`) was written, or folded at load on top of the one read back.
    pub events_since_snapshot: Cell<i64>,
    /// When this runtime last wrote `state.json` (epoch ms); 0 until it has.
    pub last_snapshot_at: Cell<i64>,
    /// `reverted_to` and `title_manual` exactly as the LOG derives them, advanced inside `commit` with every batch. This, not the live pair below, is
    /// what a fold snapshot carries in `extras`: the live `reverted_to` is lifted by the runtime `turn.started` and armed only after the revert's append
    /// returns, and the live `title_manual` is set only after the rename commits, so a snapshot written inside the very commit that moved them would
    /// carry the old value and a restart would lose the manual title or the late-capture guard. A reload from snapshot + tail must equal a reload from
    /// the whole log, and this is the value the whole log gives.
    pub log_derived: Cell<LogDerived>,
    /// The compaction in flight, from its command until its effect has ended.
    pub compacting: RefCell<Option<Rc<RunningCompaction>>>,
    pub queued_turns: RefCell<Vec<QueuedTurn>>,
    pub bound: RefCell<Option<BoundSessionShape>>,
    pub watchdog: RefCell<Option<Rc<TurnWatchdog>>>,
    /// In subscription order; one is removed by `Rc::ptr_eq`. Copied out before they are told.
    pub subscribers: RefCell<Vec<Rc<ThreadSubscription>>>,
    /// A thread directory that fails to parse marks **that thread** `error` with the parse message; it never affects another thread or host
    /// startup.
    pub parse_error: RefCell<Option<String>>,
    /// A manual rename is NEVER overwritten by a provider retitle. A client `PUT` carries a `command_id`; a provider retitle is appended by
    /// ingestion without one, which is the discriminator.
    pub title_manual: Cell<bool>,
    /// The launcher env, loaded once with the thread.
    pub launch: RefCell<Option<Rc<ThreadLaunchConfig>>>,
    /// This thread resumes a conversation and has nothing of its own yet, so the provider's history is still owed.
    ///
    /// Decided when the thread is loaded or created, NOT at session start: by then the `/turn` that triggered the start has already appended its user
    /// message, and an items-based test would never fire.
    pub history_pending: Cell<bool>,
    /// `Some` while `project_history_if_empty` replays the provider's history: what the ingestion sink produced and has not committed yet. A long
    /// conversation is hundreds of events, and committing each one alone (an fsync, an index update and a client frame apiece) made a resume take
    /// seconds; they land [`HISTORY_IMPORT_CHUNK`] at a time instead, in the order the sink saw them.
    pub history_buffer: RefCell<Option<Vec<AppendableDomainEvent>>>,
    /// The replay's progress while one runs (`report_history_import`).
    pub history_import: Cell<Option<HistoryImportProgress>>,
    /// Target of the most recent `thread.reverted`, until the next turn starts.
    ///
    /// A capture that lands after a revert belongs to a turn the revert truncated, and appending it raises the head's `turn_count` past the target,
    /// visibly undoing the rewind and leaving a checkpoint row with no turn. It cannot be derived from the fold: after the revert the head's count and
    /// the highest surviving checkpoint are equal again.
    ///
    /// The guard compares COUNTS, so it must end where the next genuine turn begins: that turn is numbered `target + 1` (turns count by order) and
    /// would otherwise be dropped, and with it every turn after it, for the life of the thread. A `turn.started` clears it (`consume`), and a host
    /// restart re-derives it the same way (`advance_log_derived`).
    pub reverted_to: Cell<Option<i64>>,
    /// Set once `capture_baseline` answers `None`: a non-git project skips checkpoints silently, and no placeholder may be written for it.
    pub checkpoints_unavailable: Cell<bool>,
    pub deleted: Cell<bool>,
    /// The requests the HOST closed itself while the adapter may still hold them (a Stop's cancel, `settle_pending_requests`; a turn end's dismissal of a
    /// stranded question, `settle_stranded_questions`), so the adapter's own report of that closure is not written as a second row
    /// (`repeats_host_closure`). Insertion-ordered, capped at [`HOST_CLOSED_REQUESTS_LIMIT`].
    pub host_closed_requests: RefCell<IndexSet<String>>,
    /// A transcript-handoff fork's conversation, as `fork-handoff.json` holds it: `None` until read for this runtime, `Some(None)`
    /// when there is none. Delivered once its `delivered_turn_id` is set.
    pub fork_handoff: RefCell<Option<Option<ForkHandoffRecord>>>,
}

/// TS's `commit` receipt argument.
pub(crate) struct CommitReceipt {
    pub command_id: String,
    pub status: CommandReceiptStatus,
    pub error: Option<AgentChatCommandError>,
}

/// What a command decided ([`Core::decide`]).
#[derive(Default)]
pub(crate) struct Decision {
    pub events: Vec<AppendableDomainEvent>,
    /// Provider work, run on the thread's effect queue after the receipt lands.
    pub effect: Option<EffectTask>,
    /// Runs **synchronously** right after the commit, still inside the command queue. The compaction queue needs this: whether a `/turn` is
    /// queued or dispatched is decided at command time, while the compaction is genuinely in flight, not later when the effect queue reaches it.
    pub schedule: Option<Box<dyn FnOnce()>>,
}

/// [`Core::ensure_session`]'s options.
#[derive(Clone, Debug, Default)]
pub(crate) struct EnsureSessionOptions {
    pub pending_turn_start: bool,
    pub rewind: Option<RollbackTarget>,
}

/// What one provider-session start is made with: TS's `desired`, `resumeCursor`, `pendingTurnStart` and `recovery` arguments in one.
#[derive(Clone, Debug)]
pub(crate) struct SessionStart {
    pub desired: DesiredSessionShape,
    pub resume_cursor: Option<Value>,
    pub pending_turn_start: bool,
    pub carry_goal: bool,
    pub rewind: Option<RollbackTarget>,
    /// The limits `desired.auto_compact_key` was made from, so the session starts with those very ones.
    pub auto_compact_limits: IndexMap<String, i64>,
}

/// What a fork's parent rows lend its replayed items, by item id ([`Core::forked_references`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct ForkedReferences {
    pub apps: IndexMap<String, McpAppReference>,
    pub images: IndexMap<String, ImageToolReference>,
}

/// TS's `createOrchestrator` closure. Always behind an `Rc`; [`Core::rc`] recovers it from `&self`.
pub(crate) struct Core {
    this: Weak<Core>,
    /// As given. Its `store`, `launch_configs` and `fork_handoffs` are NOT the ones to write through: the guarded fields below are.
    pub options: OrchestratorOptions,
    pub clock: Rc<dyn Clock>,
    pub ids: Rc<dyn IdGen>,
    pub build_event: BuildEvent,
    pub ingestion: Rc<dyn Ingestion>,
    pub checkpoints: Rc<dyn CheckpointService>,
    pub liveness: Rc<dyn LivenessRegistry>,
    pub snapshots: Rc<dyn HostProviderSnapshotRegistry>,
    pub logger: Rc<dyn AdapterLogger>,
    /// Host updates: no write of a thread this host does not own reaches the disk.
    pub ownership: Rc<ThreadOwnership>,
    pub store: Rc<dyn HostThreadStore>,
    pub launch_configs: Rc<dyn LaunchConfigStore>,
    pub fork_handoffs: Rc<dyn ForkHandoffStore>,

    pub runtimes: RefCell<IndexMap<String, Rc<ThreadRuntime>>>,
    /// Which thread owns a provider conversation: provider thread id → thread id.
    ///
    /// Two tabs resuming one provider thread would advance one cursor from two processes, an invariant to keep. The
    /// provider's own id is only knowable once a session announces it (`thread.started`), so the map is fed from there and cleared when the thread
    /// stops or is deleted. In memory only: after a host restart nothing is live, which is correct.
    pub provider_thread_owners: RefCell<IndexMap<String, String>>,
    /// In-flight `load_runtime` calls, memoised so two never build two runtimes.
    pub loading_runtimes: RefCell<IndexMap<String, Promise<Result<Rc<ThreadRuntime>>>>>,
    /// The lazy boot: threads the reconcile judged NOT orphaned from `meta.json` alone, and therefore did not fold. The
    /// stale-pending-turn settle the reconcile used to run on every one of them at boot runs instead on the thread's first load, before anyone can see
    /// it (`load_runtime`).
    pub boot_settle_pending: RefCell<IndexSet<String>>,
    pub gate: Deferred<()>,
    pub gate_queue: SerialQueue,
    pub gate_open: Cell<bool>,
    pub stopped: Cell<bool>,
    /// The one [`Core::stop`] every caller waits for.
    pub stopping: RefCell<Option<Promise<Result<()>>>>,

    /// Prepared dirs of the session starts in flight, by thread: leased from the refresh until the session is live (then the adapter's `has_session`
    /// covers it) or the start failed.
    pub starting_profile_dirs: RefCell<IndexMap<String, String>>,
    /// By child thread id: a repeat of a fork in flight waits for it.
    pub forks_in_flight: RefCell<IndexMap<String, Promise<Result<ForkHostThreadResponse>>>>,
    /// Another host's threads being forked from, by thread id: read-only views, never published in [`Self::runtimes`].
    pub foreign_parents: RefCell<IndexMap<String, Rc<ThreadRuntime>>>,
    /// Each thread's latest live account usage, for its summary (the daemon's usage service reads it per account). Memory only: a reading is only as
    /// good as the process that reported it, and the daemon persists its own.
    pub live_usage_limits: RefCell<IndexMap<String, AgentHostThreadUsageLimits>>,

    /// By thread id: when an undelivered wake stops counting.
    pub pending_wake_timers: RefCell<IndexMap<String, Timer>>,
    /// When this host's teardown began, before any adapter is torn down (`begin_teardown`, or the intentional stop's marking pass; ISO); `None` while it
    /// serves, and again when that stop is aborted (`clear_continuation_markers`).
    pub teardown_started_at: RefCell<Option<String>>,
    /// The continuations waiting to try their start again, by thread id.
    pub continuation_retry_timers: RefCell<IndexMap<String, Timer>>,

    /// The threads whose provider session is to be resumed after the gate.
    pub goal_resume_pending: RefCell<IndexSet<String>>,
    /// The goal resumes under way, chained.
    pub goal_resumes: RefCell<Promise<()>>,
    /// When the hold lease runs out (epoch ms); `None` while nobody asks for a hold.
    pub goal_hold_until: Cell<Option<i64>>,
    pub goal_hold_timer: RefCell<Option<Timer>>,
    /// The threads whose goal this host holds paused.
    pub goals_held: RefCell<IndexSet<String>>,
    /// Threads whose hold the user undid during this lease: not held again until it ends.
    pub goal_hold_released: RefCell<IndexSet<String>>,
    /// Since when a held goal has sat idle behind other work (epoch ms), by thread id.
    pub goal_hold_idle_since: RefCell<IndexMap<String, i64>>,
    /// Threads whose goal pause outlived its deadline and may land yet.
    pub late_pauses: RefCell<IndexSet<String>>,

    /// When a retirement last asked each thread's goal to hold (epoch ms): a refused hold is asked again only `RETIRE_RELEASE_BACKSTOP_MS` later.
    pub retire_hold_asked_at: RefCell<IndexMap<String, i64>>,
    /// Threads this retirement released, which an `/unretire` brings back in through the reconcile.
    pub released_while_retiring: RefCell<IndexSet<String>>,
    pub retirement: Rc<Retirement>,
    pub adoptions: RefCell<IndexMap<String, Promise<Result<bool>>>>,
    /// Adoptions' index catch-ups in flight: the test drain waits on them, a stop never does.
    pub index_catch_ups: RefCell<Vec<Promise<()>>>,
}

impl Core {
    /// The closure's set-up: the guarded stores, the liveness probe and the retirement's seams.
    pub fn new(options: OrchestratorOptions) -> Rc<Core> {
        let core = Rc::new_cyclic(|this: &Weak<Core>| {
            let clock = options.clock.clone().unwrap_or_else(system_clock);
            let ids = options.ids.clone().unwrap_or_else(system_id_gen);
            let ownership = options.ownership.clone().unwrap_or_else(|| create_thread_ownership(Default::default()));
            let fork_handoffs = options.fork_handoffs.clone().unwrap_or_else(create_memory_fork_handoff_store);
            Core {
                this: this.clone(),
                build_event: create_event_builder(clock.clone(), ids.clone()),
                clock,
                ids,
                ingestion: options.ingestion.clone(),
                checkpoints: options.checkpoints.clone(),
                liveness: options.liveness.clone(),
                snapshots: options.snapshots.clone(),
                logger: options.logger.clone(),
                store: options.store.clone().guarded(ownership.clone()),
                launch_configs: options.launch_configs.clone().guarded(ownership.clone()),
                fork_handoffs: fork_handoffs.guarded(ownership.clone()),
                runtimes: RefCell::default(),
                provider_thread_owners: RefCell::default(),
                loading_runtimes: RefCell::default(),
                boot_settle_pending: RefCell::default(),
                gate: create_deferred(),
                gate_queue: create_serial_queue(),
                gate_open: Cell::new(false),
                stopped: Cell::new(false),
                stopping: RefCell::default(),
                starting_profile_dirs: RefCell::default(),
                forks_in_flight: RefCell::default(),
                foreign_parents: RefCell::default(),
                live_usage_limits: RefCell::default(),
                pending_wake_timers: RefCell::default(),
                teardown_started_at: RefCell::default(),
                continuation_retry_timers: RefCell::default(),
                goal_resume_pending: RefCell::default(),
                goal_resumes: RefCell::new(Promise::resolved(())),
                goal_hold_until: Cell::new(None),
                goal_hold_timer: RefCell::default(),
                goals_held: RefCell::default(),
                goal_hold_released: RefCell::default(),
                goal_hold_idle_since: RefCell::default(),
                late_pauses: RefCell::default(),
                retire_hold_asked_at: RefCell::default(),
                released_while_retiring: RefCell::default(),
                retirement: create_retirement(Self::retire_seams(this, &options, ownership.clone())),
                ownership,
                adoptions: RefCell::default(),
                index_catch_ups: RefCell::default(),
                options,
            }
        });
        // A background task is live until its work ends, and only the adapter that runs it can tell (`AgentAdapter::background_task_live`).
        let this = core.this.clone();
        core.liveness.set_probe(Some(Rc::new(move |thread_id, task_id| {
            let core = this.upgrade()?;
            core.adapter_serving(thread_id)?.background_task_live(thread_id, task_id)
        })));
        core
    }

    fn retire_seams(this: &Weak<Core>, options: &OrchestratorOptions, ownership: Rc<ThreadOwnership>) -> RetireSeams {
        let on_thread_released = options.on_thread_released.clone();
        let logger = options.logger.clone();
        RetireSeams {
            ownership,
            logger: options.logger.clone(),
            loaded_thread_ids: {
                let this = this.clone();
                Rc::new(move || {
                    let Some(core) = this.upgrade() else { return Vec::new() };
                    let mut ids: IndexSet<String> = core.runtimes.borrow().keys().cloned().collect();
                    ids.extend(core.loading_runtimes.borrow().keys().cloned());
                    ids.into_iter().collect()
                })
            },
            live_work: {
                let this = this.clone();
                Rc::new(move |thread_id| this.upgrade()?.retire_live_work(thread_id))
            },
            hold_goal: {
                let this = this.clone();
                Rc::new(move |thread_id| {
                    if let Some(core) = this.upgrade() {
                        core.hold_goal_for_retire(thread_id);
                    }
                })
            },
            release: {
                let this = this.clone();
                Rc::new(move |thread_id| {
                    let core = this.upgrade();
                    Box::pin(async move {
                        match core {
                            Some(core) => core.release_thread(&thread_id).await,
                            None => Ok(false),
                        }
                    })
                })
            },
            on_released: Some(Rc::new(move |thread_id| {
                if let Some(told) = &on_thread_released
                    && let Err(error) = told(thread_id)
                {
                    logger.warn("agent-host: a thread-released listener failed", Some((&error).into()));
                }
            })),
        }
    }

    /// The `Rc` this core lives in.
    pub fn rc(&self) -> Rc<Core> {
        self.this.upgrade().expect("a borrowed core is alive")
    }

    /// TS's `clock.now().getTime()`.
    pub fn now_ms(&self) -> i64 {
        self.clock.now().ms().unwrap_or(0)
    }

    /// For a timer or a listener that must not keep the host alive.
    pub fn weak(&self) -> Weak<Core> {
        self.this.clone()
    }

    /// TS's `runtimes.get(threadId)`.
    pub fn runtime(&self, thread_id: &str) -> Option<Rc<ThreadRuntime>> {
        self.runtimes.borrow().get(thread_id).cloned()
    }

    /// TS's `[...runtimes.values()]`, in load order.
    pub fn all_runtimes(&self) -> Vec<Rc<ThreadRuntime>> {
        self.runtimes.borrow().values().cloned().collect()
    }

    /// TS's `options.adapters.get(adapterId)`.
    pub fn adapter(&self, adapter_id: AgentAdapterId) -> Option<Rc<dyn AgentAdapter>> {
        self.options.adapters.borrow().get(&adapter_id).cloned()
    }

    /// TS's `[...options.adapters]`, in registration order.
    pub fn all_adapters(&self) -> Vec<(AgentAdapterId, Rc<dyn AgentAdapter>)> {
        self.options.adapters.borrow().iter().map(|(id, adapter)| (*id, adapter.clone())).collect()
    }

    /// The adapter a loaded thread's head names.
    pub fn adapter_serving(&self, thread_id: &str) -> Option<Rc<dyn AgentAdapter>> {
        let adapter_id = self.runtime(thread_id)?.state.borrow().head.as_ref()?.adapter;
        self.adapter(adapter_id)
    }

    /// The thread index, or `None` when the host has none (TS's `options.index`).
    pub fn index(&self) -> Option<Rc<dyn ThreadIndex>> {
        self.options.index.clone()
    }
}
