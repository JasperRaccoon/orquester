//! Port of apps/daemon/src/knowledge/linking/service.ts
//!
//! Knowledge Graph linking: the coalesced, single-flight run queue (implements `KnowledgeLinkingPort`; spec "Linking runs", "Schema growth").
//!
//! Queue:
//! - `entries_changed`: `Relabelled` never links (collections are not in the graph). Anything else adds its entries to the pending set (persisted) and starts a
//!   run `KNOWLEDGE_LINK_DEBOUNCE_MS` after the LAST change, never later than `KNOWLEDGE_LINK_MAX_WAIT_MS` after the FIRST pending one (injected clock).
//! - One run at a time. Changes during a run wait for the next one, scheduled when it ends.
//! - `rebuild()` asks for a full re-extraction into a fresh myKG session; it starts at once, or after the run in flight. The recorded session switches only when
//!   the rebuild succeeds.
//!
//! A run (`state.current_run`, persisted BEFORE its child is spawned): mode `Full` (no session yet) | `Update` | `GrowSchema` | `Rebuild` → `runner.rs` argv; the
//! inbox broker (`inbox.rs`) and the worker pool (`workers.rs`) answer its tasks:
//! - success → `KnowledgeGraphPort::load(<session>/output)`, then the run's entries are `Linked` (those in `failed_chunks.json` `Failed`);
//! - failure → `Failed`, the error kept as `last_error`, the entries back in the pending set and a retry after `ERROR_RETRY_MS` (any new change retries sooner);
//! - cancelled → back in the pending set.
//! - A daemon restart re-runs an interrupted run under the same id. A survivor child is stopped first (`runner.rs` `stop_stale_mykg`: only the recorded pid while it
//!   is still that myKG child, by command line and start time; SIGTERM, a wait for its exit on the clock, SIGKILL after the grace); one that outlives that pauses
//!   the run with an error rather than start a second myKG on its session. Every new child on a known session starts from an inbox holding only answered tasks
//!   (`inbox.rs` `clear_unanswered_tasks`), so workers answer only what that child asks for, and myKG's answer cache stays. `--update` resumes from myKG's finished
//!   steps, cached shards and answered tasks; a full/rebuild run resumes its session. Worker chats still working are adopted. Every update after one that did not
//!   succeed (interrupted, failed, cancelled) first puts back the last good run's `file_manifest.json` (`mykg_files.rs` `guard_mykg_manifest`), else myKG would
//!   never see that run's edits and deletes again.
//!
//! Schema growth policy (spec: thresholds are the builder's call). myKG's `detect-schema-drift` only reports schema entries the graph no longer uses (a prune
//! signal), not new topics, so growth is driven by volume: a run uses `--append-with-grow-schema` once the entries changed since the schema was last induced or grown
//! reach `max(GROW_MIN_ENTRIES, GROW_RATIO × entries at that time)`: at least 20, and at least half as many as the schema was built from.
//!
//! Pauses (status `Paused` with a reason): `plugin-off` (a run in flight is cancelled and its chats ended), `not-installed` (likewise), `usage-limit` / `no-account`
//! (the pool waits, the myKG child keeps waiting on its inbox; its task timeout is 48 h), `error` (a failed run, retried later; also, with no retry, a `state.json` a
//! newer Orquester wrote: nothing is linked or written over (`state.rs`) while the graph it built is still loaded).
//!
//! Phase 2 (docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md, section L), all through `graph_view` (search and the concept graph, injected;
//! `None`: none of it):
//! - Neighbour context: a run's broker shows Pass 2 tasks with the concepts of the entry's nearest neighbours (`context.rs`); the entries whose task was shown a block
//!   (`context_entry_ids`, persisted with the run) record `LINK_CONTEXT_VERSION` when the run links them (`KnowledgeStorePort::set_link_context`).
//! - Automatic re-linking (`relink.rs`): with no save waiting, a run takes up to 25 entries with a vector linked with an older context version, queued by a link gap, or
//!   whose re-link failed (a bounded retry); their manifest keys and cached answers go first, so myKG extracts them again and the worker sees the context. Each re-link
//!   is recorded per version and content hash (`relink.attempts`), so an entry is never re-linked twice for the same reason. Status `relink`.
//! - Link gaps: after each graph load linking does, `find_link_gaps` queues both entries of each new pair once per pair of content hashes
//!   ([`KnowledgeLinkingService::gap_queued`]).
//! - Pair checks (`pair_checks.rs`, [`KnowledgeLinkingService::pair_checks`]): after a graph load, once nothing is left to link or re-link, a round of up to 30
//!   daemon-written tasks is answered by worker chats of its own (own inbox, broker and pool, `kp_` id); a run that wants to start ends the round first, and a pool that
//!   finds no account ends it. Its tokens count.
//! - Round task sources (`round_tasks`: concept merge checks, cluster names): each round also takes every source's own capped tasks; a source with new work (`on_work`)
//!   makes a round due, started once linking is idle (after the round in progress, if any).
//! - Rounds continue while work remains: a round that ran to its end (every task answered or handed out no more; not ended by a run, a pause, an error or a stop) and
//!   recorded an answer makes the next round due, which starts only while linking is idle and finds nothing to do once the candidates and the sources' tasks are used up.
//!   An item answered is not asked again before the next graph load, so the chain is bounded by the items there are.
//! - A round task no chat answers acceptably is handed out no more once two chats gave up on it (the round goes on without it), and counts a failed attempt; after three
//!   such rounds the item (the same pair at the same hashes, or the same source task) is given up on and never asked again (`pair-checks.json` `attempts`).
use super::pair_checks::{KnowledgePairChecks, KnowledgePairChecksOptions, PairKey};
use super::state::LinkingStateFile;
use super::turn::{KnowledgeLinkingTurn, KnowledgeLinkingTurnKind, KnowledgeLinkingTurnMember};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_LINK_DEBOUNCE_MS, KNOWLEDGE_LINK_MAX_WAIT_MS, KnowledgeLastError, KnowledgeLinkingProgress, KnowledgeLinkingState, KnowledgeRebuildEstimate,
    KnowledgeRelinkProgress, KnowledgeRunSummary, KnowledgeTokens, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerView, SessionOwner,
};
use orq_config_3::config_pkg::{
    KnowledgeCurrentRunRecord, KnowledgeLinkingStateRecord, knowledge_mykg_dir, knowledge_mykg_home_dir, knowledge_pair_checks_inbox_dir, knowledge_pair_checks_path,
    knowledge_state_path, knowledge_workers_dir,
};
use orq_knowledge_linking_1::knowledge::linking::context::KnowledgeLinkGraphView;
use orq_knowledge_linking_1::knowledge::linking::inbox::{InboxBroker, InboxSystemPromptFor};
use orq_knowledge_linking_1::knowledge::linking::runner::{MykgProcessProbe, MykgRun, SpawnMykg};
use orq_knowledge_linking_1::knowledge::linking::workers::{WorkerPause, WorkerPool, WorkerSessionPort};
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgeEntryChange, KnowledgeGraphPort, KnowledgeLinkingPort, KnowledgeRoundTaskSource, KnowledgeRuntimePort, KnowledgeSettingsPort, KnowledgeStorePort,
};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::{Promise, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

pub use orq_knowledge_linking_1::knowledge::linking::inbox::KnowledgeLinkingLogger;

pub const GROW_MIN_ENTRIES: i64 = 20;
pub const GROW_RATIO: f64 = 0.5;
/// Name-normalization calls a rebuild estimate counts while there is no graph to count types in.
pub const DEFAULT_NORMALIZE_TYPES: i64 = 10;

const DEBOUNCE_MS: i64 = KNOWLEDGE_LINK_DEBOUNCE_MS;
const MAX_WAIT_MS: i64 = KNOWLEDGE_LINK_MAX_WAIT_MS;
/// Progress files re-read while a run is in flight.
const PROGRESS_MS: i64 = 5_000;
/// How long a finished run waits for its chats to end their turns (their tokens are counted).
const SETTLE_MS: i64 = 120_000;
/// A failed run is tried again after this (sooner on any new change).
const ERROR_RETRY_MS: i64 = 30 * 60_000;

/// [`KnowledgeLinkingOptions::turn`].
#[derive(Clone)]
pub struct KnowledgeLinkingSharedTurn {
    pub turn: Rc<KnowledgeLinkingTurn>,
    pub graph_id: String,
    /// The graph's name now.
    pub graph_name: Rc<dyn Fn() -> String>,
}

/// Options of [`KnowledgeLinkingService::new`].
#[derive(Clone)]
pub struct KnowledgeLinkingOptions {
    pub appdir: String,
    /// The graph's own directory (`knowledge_graph_dir`); `None`: the root graph's, the plugin directory.
    pub graph_dir: Option<String>,
    /// The turn the graphs' linking services share (`turn.rs`: one graph does LLM work at a time), and which graph this one is. `None`: the only graph, which never
    /// waits.
    pub turn: Option<KnowledgeLinkingSharedTurn>,
    /// The system prompt a worker chat is shown for a myKG task of this graph, given the one myKG wrote (`prompts.rs`: a graph other than the root graph is indexed
    /// with subject-neutral prompts and its own subject). `None`: myKG's own.
    pub system_prompt_for: Option<InboxSystemPromptFor>,
    pub runtime: Rc<dyn KnowledgeRuntimePort>,
    pub settings: Rc<dyn KnowledgeSettingsPort>,
    pub store: Rc<dyn KnowledgeStorePort>,
    pub graph: Rc<dyn KnowledgeGraphPort>,
    /// The worker chats (`create_daemon_worker_sessions`).
    pub workers: Rc<dyn WorkerSessionPort>,
    pub clock: Rc<dyn Clock>,
    pub spawn: Option<SpawnMykg>,
    /// Reads and signals a pid (the stale-child check, `runner.rs` `stop_stale_mykg`); tests stub it. `None`: `ProcMykgProbe`.
    pub process_probe: Option<Rc<dyn MykgProcessProbe>>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
    /// Search and the concept graph as phase 2 reads them (`context.rs`): neighbour context, automatic re-linking, link gaps and pair checks. `None`: none of them
    /// (linking as before phase 2).
    pub graph_view: Option<Rc<dyn KnowledgeLinkGraphView>>,
    /// LLM work answered in the pair-check rounds beside the pair checks (concept merge checks, cluster names). Needs `graph_view` (the rounds run only with it).
    pub round_tasks: Vec<Rc<dyn KnowledgeRoundTaskSource>>,
}
impl KnowledgeLinkingOptions {
    /// The required options; the others absent.
    pub fn new(
        appdir: impl Into<String>,
        runtime: Rc<dyn KnowledgeRuntimePort>,
        settings: Rc<dyn KnowledgeSettingsPort>,
        store: Rc<dyn KnowledgeStorePort>,
        graph: Rc<dyn KnowledgeGraphPort>,
        workers: Rc<dyn WorkerSessionPort>,
        clock: Rc<dyn Clock>,
    ) -> Self {
        Self {
            appdir: appdir.into(),
            graph_dir: None,
            turn: None,
            system_prompt_for: None,
            runtime,
            settings,
            store,
            graph,
            workers,
            clock,
            spawn: None,
            process_probe: None,
            logger: None,
            graph_view: None,
            round_tasks: Vec::new(),
        }
    }
}

/// Why a run was stopped from here: what to record instead of the child's own result.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StopReason {
    Error(String),
    Cancel,
    Detach,
    /// The child is stopped and the run started again at once as a resume (it stays recorded), so myKG reads a config written for more chats.
    Relaunch,
}

/// The run in flight. Its record is the live state's `current_run`, found by `run_id`; TS shares one object between the two.
struct ActiveRun {
    run_id: String,
    run: Rc<MykgRun>,
    broker: Rc<InboxBroker>,
    pool: Rc<WorkerPool>,
    progress_timer: RefCell<Option<ClockTimer>>,
    step: RefCell<String>,
    progress: Cell<Option<KnowledgeLinkingProgress>>,
    pool_pause: RefCell<Option<WorkerPause>>,
    /// myKG's calls in flight, as its config was written for this child (`mykg_max_workers`).
    max_workers: i64,
    stop_reason: RefCell<Option<StopReason>>,
    finished: Promise<()>,
}

/// What a round task asks.
enum RoundItemKind {
    Pair(PairKey),
    Source { source: Rc<dyn KnowledgeRoundTaskSource>, payload: Value },
}

/// One task of a pair-check round: a pair check, or a round task source's item; `key` names the item (the same input) for the attempt records
/// (`KnowledgePairChecks::failed_attempt`).
struct RoundItem {
    key: String,
    label: String,
    kind: RoundItemKind,
}

/// A round of pair checks between linking runs (see the module header).
struct PairRound {
    id: String,
    broker: Rc<InboxBroker>,
    pool: Rc<WorkerPool>,
    /// Task id → what it asks.
    tasks: IndexMap<String, RoundItem>,
    /// Answers being recorded (then their files removed): awaited before the round's inbox is harvested.
    recordings: RefCell<Vec<Promise<()>>>,
    /// Tasks whose answer was recorded: the harvest never records them again.
    recorded: RefCell<IndexSet<String>>,
    ending: Cell<bool>,
    /// Every task was answered or handed out no more (not ended by linking, a pause, an error or a stop): the next round may follow.
    drained: Cell<bool>,
    /// Resolves once the round's chats ended and its inbox was cleaned.
    ended: RefCell<Promise<()>>,
}

/// [`KnowledgeLinkingService::events`].
#[derive(Clone, Default)]
pub struct KnowledgeLinkingEvents {
    /// The linking status, last run, workers or tokens moved: re-publish `KnowledgeStatus`.
    pub status: Emitter<()>,
}

/// The linking parts of `KnowledgeStatus` (`routes_linking.rs` adds the counts).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeLinkingSnapshot {
    pub linking: KnowledgeLinkingState,
    pub last_run: Option<KnowledgeRunSummary>,
    pub recent_runs: Vec<KnowledgeRunSummary>,
    pub workers: Vec<KnowledgeWorkerView>,
    pub tokens: KnowledgeTokens,
    pub last_error: Option<KnowledgeLastError>,
    /// Automatic re-linking (`KnowledgeStatus::relink`): `Some(None)` (null) when nothing is left; `None` (absent) without `graph_view`.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub relink: Option<Option<KnowledgeRelinkProgress>>,
}

/// [`KnowledgeLinkingService::rebuild`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeRebuildRequested {
    /// It waits (for the run in flight, or until linking may run).
    pub queued: bool,
    pub running: bool,
}

/// This graph in the turn the graphs share.
struct TurnMember {
    graph_id: String,
    graph_name: Option<Rc<dyn Fn() -> String>>,
    service: Weak<KnowledgeLinkingService>,
}
impl KnowledgeLinkingTurnMember for TurnMember {
    fn graph_id(&self) -> &str {
        &self.graph_id
    }
    fn graph_name(&self) -> String {
        self.graph_name.as_ref().map(|name| name()).unwrap_or_default()
    }
    fn yield_round(&self) {
        if let Some(service) = self.service.upgrade() {
            service.yield_round();
        }
    }
    fn turn_free(&self, kind: KnowledgeLinkingTurnKind) {
        if let Some(service) = self.service.upgrade() {
            service.turn_free(kind);
        }
    }
}

/// One graph's linking. Its [`KnowledgeLinkingPort`] methods (`status`, `entries_changed`) are the trait's. Work it starts goes on when a caller drops the future it
/// got.
pub struct KnowledgeLinkingService {
    pub events: KnowledgeLinkingEvents,
    /// LLM pair checks of two entries (`KnowledgePairChecksPort`, phase 2 spec "Pair checks"): hand it to search/insights. Loaded by [`start`](Self::start).
    pub pair_checks: Rc<KnowledgePairChecks>,
    /// Itself, for the work it starts.
    this: Weak<Self>,
    opts: KnowledgeLinkingOptions,
    state_file: LinkingStateFile,
    mykg_dir: String,
    home_dir: String,
    /// Shared by every graph: an empty directory the worker chats run in.
    workers_dir: String,
    pair_inbox_dir: String,
    state: RefCell<Option<KnowledgeLinkingStateRecord>>,
    active: RefCell<Option<Rc<ActiveRun>>>,
    timer: RefCell<Option<ClockTimer>>,
    starts_at: Cell<Option<i64>>,
    last_change_at: Cell<Option<i64>>,
    starting: Cell<bool>,
    /// `launch` is between its first await and `active` (so no second child is spawned beside it).
    launching: Cell<bool>,
    stopped: Cell<bool>,
    /// Changes reported before `start` loaded the state.
    early: RefCell<Vec<KnowledgeEntryChange>>,
    /// `state.json` is a newer Orquester's: nothing is linked (see `state.rs`), and this says why.
    newer_notice: RefCell<Option<KnowledgeLastError>>,
    offs: RefCell<Vec<Subscription>>,
    pair_round: RefCell<Option<Rc<PairRound>>>,
    pair_starting: Cell<bool>,
    /// Pair-check chats a previous daemon left behind (it stopped without ending its round) being closed.
    orphans_closing: RefCell<Promise<()>>,
    /// A graph load, a source's new work, or a drained round with answers since the last pair-check round.
    pair_round_due: Cell<bool>,
    /// Round items answered since the last graph load (their attempt keys): not asked again until the next one, so an answer that changed nothing (a read-only file)
    /// cannot keep the rounds going.
    round_answered: RefCell<IndexSet<String>>,
    /// `look_again_once_vectors_settle` in flight.
    vectors_wait: Cell<bool>,
    /// What the last link-gap scan read (the vectors' generation and model, the graph's content): an unchanged one is not scanned again.
    last_gap_scan: RefCell<Option<String>>,
    /// This graph in the turn the graphs share (`turn.rs`): always this same `Rc`.
    turn_member: Rc<dyn KnowledgeLinkingTurnMember>,
    /// Another graph's run asked for the turn while a round was being put together: it is not started.
    round_yielded: Cell<bool>,
    /// [`without_runs`](Self::without_runs) tasks in flight: no run starts while there is one.
    runs_held: Cell<usize>,
}
impl KnowledgeLinkingService {
    /// Does nothing until [`start`](Self::start); changes reported before are kept.
    pub fn new(options: KnowledgeLinkingOptions) -> Rc<Self> {
        let (appdir, graph_dir) = (options.appdir.as_str(), options.graph_dir.as_deref());
        let now = {
            let clock = options.clock.clone();
            Rc::new(move || clock.now())
        };
        let hash_of = {
            let store = options.store.clone();
            Rc::new(move |id: &str| store.get_meta(id).map(|meta| meta.content_hash.clone()))
        };
        let state_file = LinkingStateFile::new(knowledge_state_path(appdir, graph_dir), Some(now.clone()));
        let mykg_dir = knowledge_mykg_dir(appdir, graph_dir);
        let home_dir = knowledge_mykg_home_dir(appdir, graph_dir);
        let workers_dir = knowledge_workers_dir(appdir);
        let pair_inbox_dir = knowledge_pair_checks_inbox_dir(appdir, graph_dir);
        let pair_checks = KnowledgePairChecks::new(KnowledgePairChecksOptions {
            path: knowledge_pair_checks_path(appdir, graph_dir),
            hash_of,
            now,
            logger: options.logger.clone(),
        });
        let (graph_id, graph_name) = options.turn.as_ref().map(|shared| (shared.graph_id.clone(), shared.graph_name.clone())).unzip();
        Rc::new_cyclic(|this| Self {
            events: KnowledgeLinkingEvents::default(),
            pair_checks,
            this: this.clone(),
            opts: options,
            state_file,
            mykg_dir,
            home_dir,
            workers_dir,
            pair_inbox_dir,
            state: RefCell::default(),
            active: RefCell::default(),
            timer: RefCell::default(),
            starts_at: Cell::new(None),
            last_change_at: Cell::new(None),
            starting: Cell::new(false),
            launching: Cell::new(false),
            stopped: Cell::new(false),
            early: RefCell::default(),
            newer_notice: RefCell::default(),
            offs: RefCell::default(),
            pair_round: RefCell::default(),
            pair_starting: Cell::new(false),
            orphans_closing: RefCell::new(Promise::resolved(())),
            pair_round_due: Cell::new(false),
            round_answered: RefCell::default(),
            vectors_wait: Cell::new(false),
            last_gap_scan: RefCell::default(),
            turn_member: Rc::new(TurnMember { graph_id: graph_id.unwrap_or_default(), graph_name, service: this.clone() }),
            round_yielded: Cell::new(false),
            runs_held: Cell::new(0),
        })
    }

    // Lifecycle

    /// Loads `state.json`, loads the recorded graph, resumes an interrupted run or schedules one.
    pub async fn start(&self) -> Result<()> {
        todo!()
    }
    /// The daemon is stopping: the child is stopped (the run stays recorded, so the next start re-runs it), its chats are left in the agent host, timers end.
    pub async fn stop(&self) {
        todo!()
    }
    /// The graph is being deleted: unlike [`stop`](Self::stop) (which leaves the run recorded and its chats running for the next start), the run in flight is cancelled
    /// and its chats ended, an idle round is interrupted, and nothing is scheduled again.
    pub async fn discard(&self) {
        todo!()
    }

    // The turn the graphs share

    /// Another graph's run wants the turn: the idle round ends (its chats finish their task) and is due again.
    fn yield_round(&self) {
        todo!()
    }
    /// The turn is free: start what was waiting for it (synchronously up to taking the turn).
    fn turn_free(&self, kind: KnowledgeLinkingTurnKind) {
        todo!()
    }

    // Rebuild

    /// Asks for a full re-extraction (spec "Rebuild graph"): now, or after the run in flight.
    pub async fn rebuild(&self) -> Result<KnowledgeRebuildRequested> {
        todo!()
    }
    /// Expected myKG tasks for a rebuild: an APPROXIMATION shown as information only (spec "Schema growth"); the rebuild induces its schema afresh, so its types, and
    /// myKG's batching, may differ:
    /// - Pass 1: one call per ~16k-token batch of the corpus (at most 25), plus harmonize and review;
    /// - Pass 2: one call per ~16k tokens of each entry (one entry per call, `batch_per_file`);
    /// - name normalization: one call per concept type (`batch_token_target: 1`, `mykg_config.rs`) that has at least two names to merge (myKG skips a type with one),
    ///   counted on the CURRENT graph's types, or [`DEFAULT_NORMALIZE_TYPES`] while there is no graph.
    pub async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        todo!()
    }

    // Worker protocol

    /// The session is a worker chat of the run in flight, or of the pair-check round (its owner names that run).
    pub fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        todo!()
    }
    /// The chat's next task (long-polling), or with `task_id` the task it holds read again, for a later part (`InboxBroker::held`: no wait, no lease, nothing counted); a
    /// task it does not hold is refused with `KNOWLEDGE_INVALID`.
    pub async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        todo!()
    }
    /// One answer (`InboxBroker::submit`); refused while no run or round is in flight.
    pub async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        todo!()
    }

    // Status parts

    pub fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        todo!()
    }
    /// Entries queued for re-linking by link gaps (phase 2 spec, "Link gaps"), until a run re-links them: the insights' `queued` flag of a gap is "both of its entries are
    /// in here".
    pub fn gap_queued(&self) -> IndexSet<String> {
        self.state.borrow().as_ref().map(|state| state.relink.gap_queue.iter().cloned().collect()).unwrap_or_default()
    }
    /// Resolves once no pair-check round runs and a previous daemon's are closed (tests, shutdown).
    pub async fn pair_checks_idle(&self) {
        todo!()
    }
    /// The recorded myKG session's output dir (the graph), or `None` before the first run.
    pub fn graph_dir(&self) -> Option<String> {
        todo!()
    }
    /// Runs `task` while no linking run starts on this graph, so the concept graph's files stay as the last run left them (an export copies them). Refused
    /// (`KNOWLEDGE_BUSY`) while a run is recorded: running, starting, or waiting to be resumed. Rounds between runs go on: they write none of myKG's files. The state on
    /// disk is current when `task` starts.
    pub async fn without_runs<T, F, Fut>(&self, task: F) -> Result<T>
    where
        T: Clone + 'static,
        F: FnOnce() -> Fut + 'static,
        Fut: Future<Output = Result<T>> + 'static,
    {
        todo!()
    }
    /// Resolves when the run in flight (if any) has ended and been recorded (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }
}
impl KnowledgeLinkingPort for KnowledgeLinkingService {
    fn status(&self) -> KnowledgeLinkingState {
        todo!()
    }
    fn entries_changed(&self, change: &KnowledgeEntryChange) {
        todo!()
    }
}
