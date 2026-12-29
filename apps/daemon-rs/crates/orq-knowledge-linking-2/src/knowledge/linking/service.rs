//! Port of apps/daemon/src/knowledge/linking/service.ts
//!
//! Knowledge Graph linking: the coalesced, single-flight run queue (implements `KnowledgeLinkingPort`).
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
//! Schema growth policy. myKG's `detect-schema-drift` only reports schema entries the graph no longer uses (a prune
//! signal), not new topics, so growth is driven by volume: a run uses `--append-with-grow-schema` once the entries changed since the schema was last induced or grown
//! reach `max(GROW_MIN_ENTRIES, GROW_RATIO × entries at that time)`: at least 20, and at least half as many as the schema was built from.
//!
//! Pauses (status `Paused` with a reason): `plugin-off` (a run in flight is cancelled and its chats ended), `not-installed` (likewise), `usage-limit` / `no-account`
//! (the pool waits, the myKG child keeps waiting on its inbox; its task timeout is 48 h), `error` (a failed run, retried later; also, with no retry, a `state.json` a
//! newer Orquester wrote: nothing is linked or written over (`state.rs`) while the graph it built is still loaded).
//!
//! Phase 2, all through `graph_view` (search and the concept graph, injected; `None`: none of it):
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
use super::pair_checks::{
    KnowledgePairChecks, KnowledgePairChecksOptions, PAIR_CHECK_INPUT_VERSION, PAIR_CHECK_MAX_PER_RUN, PAIR_CHECK_STEP, PAIR_CHECK_V1_BODY_CHARS,
    PairCheckCandidatesOptions, PairCheckEntryInfo, PairCheckSide, PairCheckTaskEntries, PairKey, ROUND_TASK_MAX_GIVE_UPS, RoundAttemptItem, accepted_round_answer,
    harvest_pair_check_inbox, pair_check_candidates, pair_check_item_key, parse_pair_check_answer, remove_pair_check_task, round_task_id, validate_pair_check_answer,
    write_pair_check_task, write_round_task,
};
use super::relink::{
    LINK_CONTEXT_VERSION, QueueLinkGapsOptions, RELINK_RETRIES_MAX, SettledRelink, pick_relink_batch, prepare_relink_batch, queue_link_gaps, record_relink_attempts,
    relink_backlog, relink_batch_max, relink_status, reset_relink_wave, settle_relink,
};
use super::state::LinkingStateFile;
use super::turn::{KnowledgeLinkingTurn, KnowledgeLinkingTurnKind, KnowledgeLinkingTurnMember};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_LINK_DEBOUNCE_MS, KNOWLEDGE_LINK_MAX_WAIT_MS, KnowledgeErrorCode, KnowledgeLastError, KnowledgeLinkState, KnowledgeLinkingProgress, KnowledgeLinkingState,
    KnowledgePauseReason, KnowledgeRebuildEstimate, KnowledgeRelinkProgress, KnowledgeRunMode, KnowledgeRunOutcome, KnowledgeRunSummary, KnowledgeTokenCount,
    KnowledgeTokens, KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerState, KnowledgeWorkerSubmitResponse, KnowledgeWorkerView, SessionOwner,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_RECENT_RUNS_MAX, KNOWLEDGE_RECENT_WORKERS_MAX, KNOWLEDGE_TOKEN_DAYS_MAX, KnowledgeCurrentRunRecord, KnowledgeLastErrorRecord,
    KnowledgeLinkingStateRecord, KnowledgePauseRecord, KnowledgePauseRecordReason, KnowledgeRunRecord, KnowledgeRunRecordMode, KnowledgeRunRecordOutcome,
    KnowledgeSchemaGrowthRecord, KnowledgeTokenPairRecord, KnowledgeWorkerRecord, KnowledgeWorkerRecordState, knowledge_mykg_dir, knowledge_mykg_home_dir,
    knowledge_pair_checks_inbox_dir, knowledge_pair_checks_path, knowledge_state_path, knowledge_workers_dir,
};
use orq_knowledge_linking_1::knowledge::linking::context::{EntryDocumentLocator, KnowledgeLinkGraphView, context_ready, link_context_provider};
use orq_knowledge_linking_1::knowledge::linking::inbox::{InboxBroker, InboxBrokerOptions, InboxSystemPromptFor, clear_unanswered_tasks, pass2_answer_problem};
use orq_knowledge_linking_1::knowledge::linking::mykg_config::{MykgConfigOptions, mykg_max_workers, write_mykg_config};
use orq_knowledge_linking_1::knowledge::linking::mykg_files::{
    GrowSchemaResume, MykgSessionPaths, commit_mykg_manifest, drop_manifest_entries, grow_schema_resume, guard_mykg_manifest, is_mykg_session_name, mykg_session_paths,
    read_failed_entry_ids, read_manifest_entry_ids, read_mykg_progress, restore_good_graph, save_good_graph,
};
use orq_knowledge_linking_1::knowledge::linking::runner::{
    MykgProcessProbe, MykgRun, MykgRunDeps, MykgRunResult, MykgRunSpec, ProcMykgProbe, SpawnMykg, StaleMykgChild, StaleMykgOutcome, StopStaleMykgOptions, stop_stale_mykg,
};
use orq_knowledge_linking_1::knowledge::linking::workers::{WorkerPause, WorkerPool, WorkerPoolEvent, WorkerPoolOptions, WorkerSessionPort};
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgeGraphPort, KnowledgeLinkingPort, KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource,
    KnowledgeRuntimePort, KnowledgeSettingsPort, KnowledgeStorePort,
};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeError;
use orq_knowledge_search_3::knowledge::search::gaps::link_gap_concept_key;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::abort::AbortSignal;
use rt::date::{self, Date};
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, RmOptions};
use rt::{Deferred, Error, Promise, Result, crypto, fs, json, path, sort, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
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
    mode: KnowledgeRunRecordMode,
    /// The record as the run ended, once the state holds it no more.
    ended_record: RefCell<Option<KnowledgeCurrentRunRecord>>,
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
    finished: Deferred<()>,
}
impl ActiveRun {
    /// The first reason stays.
    fn stop_with(&self, reason: StopReason) {
        self.stop_reason.borrow_mut().get_or_insert(reason);
    }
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
impl RoundItem {
    fn step(&self) -> &str {
        match &self.kind {
            RoundItemKind::Pair(_) => PAIR_CHECK_STEP,
            RoundItemKind::Source { source, .. } => source.step(),
        }
    }
}

/// A round of pair checks between linking runs (see the module header).
struct PairRound {
    id: String,
    broker: Rc<InboxBroker>,
    pool: Rc<WorkerPool>,
    /// Task id → what it asks.
    tasks: Rc<IndexMap<String, RoundItem>>,
    /// Answers being recorded (then their files removed), by task id: awaited before the round's inbox is harvested.
    recordings: RefCell<IndexMap<String, Promise<()>>>,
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
    /// LLM pair checks of two entries (`KnowledgePairChecksPort`): hand it to search/insights. Loaded by [`start`](Self::start).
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
    /// `start` still reads the state's graph: nothing launches meanwhile (it may be putting `output/` back), and `start` launches or schedules at its end.
    loading: Cell<bool>,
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
            loading: Cell::new(false),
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
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        rt::spawn(async move { this.start_now().await }).await
    }
    async fn start_now(self: &Rc<Self>) -> Result<()> {
        self.stopped.set(false);
        self.loading.set(true);
        let state = self.state_file.load().await?;
        self.state.replace(Some(state));
        self.newer_notice.replace(self.state_file.newer().map(|newer| KnowledgeLastError {
            message: format!(
                "The linking state was written by a newer Orquester (state version {}). Linking is paused so this version does not change that version's runs; the graph it built is still shown. Update Orquester to link again.{}",
                newer.version,
                if newer.writable { "" } else { " The state file is kept exactly as it is." }
            ),
            at: self.now_iso(),
        }));
        for change in self.early.take() {
            self.changed(&change);
        }
        if !self.is_newer() {
            self.queue_unrecorded();
        }
        // A pair-check round is never resumed: chats a crashed daemon left are closed, their tokens counted.
        if !self.is_newer() {
            let this = self.clone();
            let closing = rt::spawn(async move {
                if let Err(error) = this.close_orphan_pair_workers().await {
                    this.warn("knowledge linking: pair-check chats a previous daemon left could not be closed", &error);
                }
            });
            self.orphans_closing.replace(closing);
        }
        let on_environment = |this: &Weak<Self>| {
            let this = this.clone();
            move || {
                if let Some(this) = this.upgrade() {
                    this.on_environment_changed();
                }
            }
        };
        let settings_off = self.opts.settings.on_change(Rc::new(on_environment(&self.this)));
        self.offs.borrow_mut().push(settings_off);
        let changed = on_environment(&self.this);
        let runtime_off = self.opts.runtime.on_change(Rc::new(move |_| changed()));
        self.offs.borrow_mut().push(runtime_off);
        if self.opts.graph_view.is_some() {
            self.pair_checks.load().await;
            // A source with new work (concept checks after planning, clusters to name) asks for a round.
            for source in &self.opts.round_tasks {
                let this = self.this.clone();
                let off = source.on_work(Rc::new(move || {
                    if let Some(this) = this.upgrade() {
                        this.round_work_arrived();
                    }
                }));
                if let Some(off) = off {
                    self.offs.borrow_mut().push(off);
                }
            }
        }
        if let Some(paths) = self.session_paths() {
            // A run that failed or was stopped (or a daemon that stopped mid-run) left `output/` empty.
            if let Err(error) = restore_good_graph(&paths).await {
                self.warn("knowledge linking: the good graph could not be put back", &error);
            }
            if fs::exists(&paths.nodes).await {
                match self.opts.graph.load(&paths.output).await {
                    Ok(_) if !self.is_newer() => self.after_graph_load().await,
                    Ok(_) => {}
                    Err(error) => self.warn("knowledge linking: the recorded graph could not be loaded", &error),
                }
            }
        }
        self.loading.set(false);
        let current = self.current_run();
        if self.is_newer() {
            // A newer build's run is not this build's to resume or stop.
        } else if let Some(current) = current {
            // A resumed run stops the previous daemon's child itself (`launch_now`); else it is stopped here.
            if self.can_run() && self.runs_held.get() == 0 {
                self.launch(true).await?;
            } else {
                self.stop_stale(&current).await;
            }
        } else {
            self.schedule();
        }
        if !self.is_newer() {
            self.look_again_once_vectors_settle();
        }
        self.emit_status();
        Ok(())
    }
    /// Entries that wait for linking but are in no record of it (saved while linking could not start) are queued.
    fn queue_unrecorded(&self) {
        let metas = self.opts.store.list_meta();
        let now = self.now_iso();
        let queued = self.with_state(|state| {
            let recorded: IndexSet<&String> = state.pending_entry_ids.iter().chain(state.current_run.iter().flat_map(|run| &run.entry_ids)).collect();
            let missed: Vec<String> =
                metas.iter().filter(|meta| meta.link_state == KnowledgeLinkState::Pending && !recorded.contains(&meta.id)).map(|meta| meta.id.clone()).collect();
            if missed.is_empty() {
                return false;
            }
            state.pending_entry_ids.extend(missed);
            state.pending_since.get_or_insert(now);
            true
        });
        if queued == Some(true) {
            self.persist();
        }
    }
    /// At a start (and after an embedder change) entry vectors are still loading: re-linking and pair checks see none and would wait for the next entry change. Look
    /// again once they have settled.
    fn look_again_once_vectors_settle(self: &Rc<Self>) {
        if self.vectors_wait.get() {
            return;
        }
        let Some(settled) = self.opts.graph_view.as_ref().and_then(|view| view.vectors_settled()) else { return };
        self.vectors_wait.set(true);
        let this = self.clone();
        rt::spawn(async move {
            if let Err(error) = settled.await {
                this.warn("knowledge linking: waiting for entry vectors failed", &error);
            }
            // TS's `.catch(…).then(…)`: two microtasks. Whoever awaited the start, and the status it ended with, go first: this look is a status of its own.
            rt::promise::after_microtasks(2).await;
            this.vectors_wait.set(false);
            if this.stopped.get() || this.is_newer() {
                return;
            }
            this.schedule();
            this.emit_status();
        })
        .detach();
    }
    /// The daemon is stopping: the child is stopped (the run stays recorded, so the next start re-runs it), its chats are left in the agent host, timers end.
    pub async fn stop(&self) {
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move { this.stop_now().await }).await;
    }
    async fn stop_now(self: &Rc<Self>) {
        self.stopped.set(true);
        for off in self.offs.take() {
            off.off();
        }
        self.clear_timer();
        if let Some(active) = self.active() {
            active.stop_reason.replace(Some(StopReason::Detach));
            active.pool.detach();
            active.run.cancel();
            active.finished.promise().await;
        }
        if let Some(round) = self.pair_round() {
            self.end_pair_round(&round, true);
            let ended = round.ended.borrow().clone();
            ended.await;
        }
        let orphans = self.orphans_closing.borrow().clone();
        orphans.await;
        self.state_file.flush().await;
        self.pair_checks.flush().await;
        if let Some(shared) = &self.opts.turn {
            shared.turn.leave(&self.turn_member);
        }
    }
    /// The graph is being deleted: unlike [`stop`](Self::stop) (which leaves the run recorded and its chats running for the next start), the run in flight is cancelled
    /// and its chats ended, an idle round is interrupted, and nothing is scheduled again.
    pub async fn discard(&self) {
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            this.stopped.set(true);
            if let Some(active) = this.active() {
                active.stop_with(StopReason::Cancel);
                active.pool.stop().detach();
                active.run.cancel();
                active.finished.promise().await;
            }
            this.stop_now().await;
        })
        .await;
    }

    // The turn the graphs share

    /// Whether this graph may do LLM work now; false: it waits, and `turn_free` is called when it can.
    fn take_turn(&self, kind: KnowledgeLinkingTurnKind) -> bool {
        self.opts.turn.as_ref().is_none_or(|shared| shared.turn.take(&self.turn_member, kind))
    }
    /// Gives the turn back once nothing here runs or is starting (a run, a round).
    fn sync_turn(&self) {
        let busy = self.active.borrow().is_some() || self.starting.get() || self.launching.get() || self.pair_round.borrow().is_some() || self.pair_starting.get();
        if busy {
            return;
        }
        if let Some(shared) = &self.opts.turn {
            shared.turn.release(&self.turn_member);
        }
    }
    /// Another graph's run wants the turn: the idle round ends (its chats finish their task) and is due again.
    fn yield_round(self: &Rc<Self>) {
        if let Some(round) = self.pair_round() {
            self.pair_round_due.set(true);
            self.end_pair_round(&round, false);
        } else if self.pair_starting.get() {
            self.pair_round_due.set(true);
            self.round_yielded.set(true);
        }
    }
    /// The turn is free: start what was waiting for it (synchronously up to taking the turn).
    fn turn_free(self: &Rc<Self>, kind: KnowledgeLinkingTurnKind) {
        if self.stopped.get() {
            return;
        }
        let this = self.clone();
        rt::spawn(async move {
            let started = match kind {
                KnowledgeLinkingTurnKind::Run => this.maybe_start().await,
                KnowledgeLinkingTurnKind::Round => this.maybe_start_pair_round().await,
            };
            if let Err(error) = started {
                this.warn("knowledge linking: could not start after waiting for another graph", &error);
            }
        })
        .detach();
        self.emit_status();
    }

    // The port

    fn changed(self: &Rc<Self>, change: &KnowledgeEntryChange) {
        if change.kind == KnowledgeEntryChangeKind::Relabelled || change.entry_ids.is_empty() {
            return;
        }
        self.pair_checks.entries_changed(&change.entry_ids);
        let now = self.now();
        let queued = self.with_state(|state| {
            let mut pending: IndexSet<String> = std::mem::take(&mut state.pending_entry_ids).into_iter().collect();
            pending.extend(change.entry_ids.iter().cloned());
            state.pending_entry_ids = pending.into_iter().collect();
            state.pending_since.get_or_insert_with(|| iso(now));
            // A new change retries a failed run (with the next debounce) rather than waiting for the retry.
            state.pause.take_if(|pause| pause.reason == KnowledgePauseRecordReason::Error);
        });
        if queued.is_none() {
            self.early.borrow_mut().push(change.clone());
            return;
        }
        self.last_change_at.set(Some(ms(now)));
        self.persist();
        if self.active.borrow().is_none() {
            self.schedule();
        }
        self.emit_status();
    }

    // Rebuild

    /// Asks for a full re-extraction: now, or after the run in flight.
    pub async fn rebuild(&self) -> Result<()> {
        let Some(this) = self.this.upgrade() else { return Err(not_started()) };
        rt::spawn(async move { this.rebuild_now().await }).await
    }
    async fn rebuild_now(self: &Rc<Self>) -> Result<()> {
        self.require_state()?;
        if self.active.borrow().as_ref().is_some_and(|active| active.mode == KnowledgeRunRecordMode::Rebuild) {
            return Ok(());
        }
        let before = self.with_state(|state| {
            let before = (state.rebuild_requested, state.pause.clone());
            state.rebuild_requested = true;
            state.pause.take_if(|pause| pause.reason == KnowledgePauseRecordReason::Error);
            before
        });
        if let Err(error) = self.save().await {
            // The caller is told it failed: nothing stays queued for it.
            if let Some((rebuild_requested, pause)) = before {
                self.with_state(|state| {
                    state.rebuild_requested = rebuild_requested;
                    state.pause = state.pause.take().or(pause);
                });
            }
            return Err(error);
        }
        if self.active.borrow().is_some() || !self.can_run() {
            self.emit_status();
            return Ok(());
        }
        self.clear_timer();
        self.maybe_start().await
    }
    /// Expected myKG tasks for a rebuild: an APPROXIMATION shown as information only; the rebuild induces its schema afresh, so its types, and
    /// myKG's batching, may differ:
    /// - Pass 1: one call per ~16k-token batch of the corpus (at most 25), plus harmonize and review;
    /// - Pass 2: one call per ~16k tokens of each entry (one entry per call, `batch_per_file`);
    /// - name normalization: one call per concept type (`batch_token_target: 1`, `mykg_config.rs`) that has at least two names to merge (myKG skips a type with one),
    ///   counted on the CURRENT graph's types, or [`DEFAULT_NORMALIZE_TYPES`] while there is no graph.
    pub async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        const BATCH_TOKENS: i64 = 16_000;
        let entries = self.opts.store.list_meta();
        let (mut total, mut pass2) = (0, 0);
        for entry in entries.iter() {
            let file = path::join(&[self.opts.store.mykg_input_dir(), &format!("{}.md", entry.id)]);
            let tokens = fs::stat(&file).await.map_or(0, |stat| div_ceil(stat.size as i64, 4));
            total += tokens;
            pass2 += div_ceil(tokens, BATCH_TOKENS).max(1);
        }
        if entries.is_empty() {
            return Ok(KnowledgeRebuildEstimate { entries: 0, tasks: 0 });
        }
        let pass1 = div_ceil(total, BATCH_TOKENS).max(1).min(25) + 2;
        let types = self.opts.graph.concept_types();
        let normalize = if types.is_empty() { DEFAULT_NORMALIZE_TYPES } else { types.values().filter(|concepts| **concepts >= 2).count() as i64 };
        Ok(KnowledgeRebuildEstimate { entries: entries.len() as i64, tasks: pass1 + pass2 + normalize })
    }

    // Worker protocol

    /// The session is a worker chat of the run in flight, or of the pair-check round (its owner names that run).
    pub fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        let Some(SessionOwner::KnowledgeIndexer(owner)) = owner else { return false };
        self.active.borrow().as_ref().is_some_and(|active| active.run_id == owner.run_id)
            || self.pair_round.borrow().as_ref().is_some_and(|round| round.id == owner.run_id)
    }
    /// The chat's next task (long-polling), or with `task_id` the task it holds read again, for a later part (`InboxBroker::held`: no wait, no lease, nothing counted); a
    /// task it does not hold is refused with `KNOWLEDGE_INVALID`.
    pub async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        let Some(broker) = self.broker_for(session_id) else {
            return Ok(KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunFinished });
        };
        if let Some(task_id) = task_id {
            return broker.held(session_id, task_id).map_err(|error| KnowledgeError::new(KnowledgeErrorCode::Invalid, error).into());
        }
        let session_id = session_id.to_owned();
        rt::spawn(async move { broker.next(&session_id, signal).await }).await
    }
    /// One answer (`InboxBroker::submit`); refused while no run or round is in flight.
    pub async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        let Some(broker) = self.broker_for(session_id) else {
            return Ok(KnowledgeWorkerSubmitResponse::Refused { error: "No linking run is in flight; end your turn.".to_owned() });
        };
        let (session_id, task_id, answer) = (session_id.to_owned(), task_id.to_owned(), answer.to_owned());
        rt::spawn(async move { broker.submit(&session_id, &task_id, &answer, signal).await }).await
    }
    /// The pair-check round's broker for its own chats (or any chat while no run is in flight), else the run's.
    fn broker_for(&self, session_id: &str) -> Option<Rc<InboxBroker>> {
        let active = self.active();
        if let Some(round) = self.pair_round().filter(|round| round.broker.knows(session_id) || active.is_none()) {
            return Some(round.broker.clone());
        }
        active.map(|active| active.broker.clone())
    }

    // Status parts

    pub fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        let running = self.active().and_then(|active| self.read_record(&active, running_summary));
        let mut snapshot = KnowledgeLinkingSnapshot { linking: self.status(), ..Default::default() };
        let is_running = running.is_some();
        snapshot.recent_runs.extend(running);
        if let Some(state) = &*self.state.borrow() {
            snapshot.recent_runs.extend(state.recent_runs.iter().map(to_run_summary));
            snapshot.workers = state.workers.iter().map(to_worker_view).collect();
            snapshot.tokens.total = KnowledgeTokenCount { r#in: state.tokens.total.in_, out: state.tokens.total.out };
            snapshot.last_error = state.last_error.as_ref().map(|error| KnowledgeLastError { message: error.message.clone(), at: error.at.clone() });
        }
        if is_running {
            snapshot.recent_runs.truncate(KNOWLEDGE_RECENT_RUNS_MAX);
        }
        snapshot.last_run = snapshot.recent_runs.first().cloned();
        let now = self.now();
        snapshot.tokens.week = self.state.borrow().as_ref().map(|state| week_tokens(state, now)).unwrap_or_default();
        if let Some(notice) = &*self.newer_notice.borrow() {
            snapshot.last_error = Some(notice.clone());
        }
        if self.opts.graph_view.is_some() {
            let pending = self.relink_backlog().len();
            snapshot.relink = Some(self.state.borrow().as_ref().and_then(|state| relink_status(&state.relink, pending)));
        }
        snapshot
    }
    /// Entries queued for re-linking by link gaps, until a run re-links them: the insights' `queued` flag of a gap is "both of its entries are
    /// in here".
    pub fn gap_queued(&self) -> IndexSet<String> {
        self.state.borrow().as_ref().map(|state| state.relink.gap_queue.iter().cloned().collect()).unwrap_or_default()
    }
    /// Resolves once no pair-check round runs and a previous daemon's are closed (tests, shutdown).
    pub async fn pair_checks_idle(&self) {
        let orphans = self.orphans_closing.borrow().clone();
        orphans.await;
        loop {
            let round = self.pair_round();
            if round.is_none() && !self.pair_starting.get() {
                return;
            }
            // A round's `ended` is only its end once it is ending (before, an already settled promise: awaiting it in this loop would starve the round itself of the
            // event loop).
            match round.filter(|round| round.ending.get()) {
                Some(round) => {
                    let ended = round.ended.borrow().clone();
                    ended.await;
                }
                None => rt::promise::tick().await,
            }
        }
    }
    /// The recorded myKG session's output dir (the graph), or `None` before the first run.
    pub fn graph_dir(&self) -> Option<String> {
        self.session_paths().map(|paths| paths.output)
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
        let recorded = self.state.borrow().as_ref().is_some_and(|state| state.current_run.is_some());
        if self.active.borrow().is_some() || self.starting.get() || self.launching.get() || recorded {
            return Err(KnowledgeError::new(KnowledgeErrorCode::Busy, "This graph is being linked. Export it once linking has finished.").into());
        }
        let Some(this) = self.this.upgrade() else { return Err(not_started()) };
        this.runs_held.set(this.runs_held.get() + 1);
        rt::spawn(async move {
            this.state_file.flush().await;
            let done = task().await;
            this.runs_held.set(this.runs_held.get() - 1);
            // A run that came due meanwhile starts now, a recorded one (loaded by `start` meanwhile) first.
            if this.runs_held.get() == 0 && !this.stopped.get() && this.active.borrow().is_none() && !this.resume_recorded() {
                this.schedule();
            }
            done
        })
        .await
    }
    /// Resolves when the run in flight (if any) has ended and been recorded (tests, shutdown).
    pub async fn idle(&self) {
        while let Some(active) = self.active() {
            active.finished.promise().await;
        }
    }

    // Scheduling

    fn can_run(&self) -> bool {
        !self.stopped.get() && !self.is_newer() && self.opts.settings.enabled() && self.opts.runtime.current().is_some()
    }
    fn on_environment_changed(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        if let Some(round) = self.pair_round().filter(|_| !self.can_run()) {
            self.end_pair_round(&round, true);
        }
        if let Some(active) = self.active() {
            if !self.can_run() {
                // Plugin off or runtime gone: the run is cancelled and its chats end now.
                active.stop_with(StopReason::Cancel);
                active.pool.stop().detach();
                active.run.cancel();
                self.emit_status();
                return;
            }
            let concurrency = self.opts.settings.get().concurrency;
            active.pool.set_concurrency(concurrency);
            // myKG reads its calls in flight when it starts: more chats than its child can keep busy relaunch the child, a resume that asks nothing already answered
            // again. Fewer need nothing.
            let has_session = self.read_record(&active, |record| non_empty(record.session.as_deref()).is_some()).unwrap_or(false);
            if mykg_max_workers(concurrency) > active.max_workers && has_session && active.stop_reason.borrow().is_none() {
                active.stop_reason.replace(Some(StopReason::Relaunch));
                active.pool.stop().detach();
                active.run.cancel();
                self.emit_status();
            }
            return;
        }
        if self.resume_recorded() {
            return;
        }
        self.schedule();
        // A new embedder backfills its vectors in the background: look again once they are in.
        self.look_again_once_vectors_settle();
        self.emit_status();
    }
    /// Resumes the recorded run in the background; false when there is none, or it cannot run.
    fn resume_recorded(self: &Rc<Self>) -> bool {
        let resumes = self.current_run().is_some() && self.can_run();
        if resumes {
            self.launch_in_background("knowledge linking: resume failed");
        }
        resumes
    }
    fn schedule(self: &Rc<Self>) {
        self.clear_timer();
        self.starts_at.set(None);
        if self.state.borrow().is_none() || self.active.borrow().is_some() || !self.can_run() {
            return;
        }
        let now = ms(self.now());
        enum Next {
            At(i64),
            Relink,
            Wait,
        }
        let next = self.with_state(|state| {
            // A failed run (a failed rebuild included) waits for its retry; asking again clears the pause.
            if let Some(pause) = state.pause.as_ref().filter(|pause| pause.reason == KnowledgePauseRecordReason::Error) {
                return non_empty(pause.resumes_at.as_deref()).and_then(date::parse_ms).map_or(Next::Wait, Next::At);
            }
            if state.rebuild_requested {
                return Next::At(now);
            }
            if let Some(since) = non_empty(state.pending_since.as_deref()).filter(|_| !state.pending_entry_ids.is_empty()) {
                let last = self.last_change_at.get().unwrap_or(now);
                return Next::At(date::parse_ms(since).map_or(last + DEBOUNCE_MS, |first| (last + DEBOUNCE_MS).min(first + MAX_WAIT_MS)));
            }
            Next::Relink
        });
        let at = match next {
            Some(Next::At(at)) => at,
            // Re-linking goes through the normal cadence, one batch per run.
            Some(Next::Relink) if self.session().is_some() && !self.relink_backlog().is_empty() => now + DEBOUNCE_MS,
            Some(Next::Relink) => {
                // Nothing to link: a pair-check round may use the workers now.
                self.pair_round_in_background();
                return;
            }
            Some(Next::Wait) | None => return,
        };
        self.starts_at.set(Some(at));
        let this = self.clone();
        let fire = move || {
            this.timer.replace(None);
            rt::spawn(async move {
                if let Err(error) = this.maybe_start().await {
                    this.warn("knowledge linking: a run could not start", &error);
                }
            })
            .detach();
        };
        let timer = self.opts.clock.set_timeout(Box::new(fire), (at - now).max(0));
        self.timer.replace(Some(timer));
    }
    async fn maybe_start(self: &Rc<Self>) -> Result<()> {
        let busy = self.active.borrow().is_some() || self.starting.get() || self.launching.get() || self.loading.get() || self.runs_held.get() > 0;
        if self.state.borrow().is_none() || busy || !self.can_run() {
            return Ok(());
        }
        if self.current_run().is_some() {
            // A recorded run that did not get going (a failed resume): it goes first, under its id.
            return self.launch(true).await;
        }
        self.with_state(|state| state.pause.take_if(|pause| pause.reason == KnowledgePauseRecordReason::Error));
        let Some(mode) = self.next_mode() else {
            self.emit_status();
            return Ok(());
        };
        // Another graph links now: this run starts when the turn is free (`turn_free`).
        if !self.take_turn(KnowledgeLinkingTurnKind::Run) {
            self.emit_status();
            return Ok(());
        }
        self.starting.set(true);
        let started = self.start_run(mode).await;
        self.starting.set(false);
        self.sync_turn();
        started
    }
    /// The turn is taken: records a run of this mode and starts it.
    async fn start_run(self: &Rc<Self>, mode: KnowledgeRunRecordMode) -> Result<()> {
        // Linking goes first: a pair-check round in progress ends (its chats finish their task).
        if let Some(round) = self.pair_round() {
            self.end_pair_round(&round, false);
        }
        let metas = self.opts.store.list_meta();
        let now = self.now_iso();
        let updates = updates(mode);
        let relink_ids = if updates {
            let (backlog, max) = (self.relink_backlog(), relink_batch_max(self.opts.settings.get().concurrency));
            self.with_state(|state| pick_relink_batch(&state.relink, &backlog, !state.pending_entry_ids.is_empty(), max)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let id = mint_id("kr_");
        self.with_state(|state| {
            let session = if updates { state.session.clone() } else { state.resume_session.clone().filter(|session| is_mykg_session_name(session)) };
            let entry_ids: IndexSet<String> =
                if updates { state.pending_entry_ids.iter().chain(&relink_ids).cloned().collect() } else { metas.iter().map(|meta| meta.id.clone()).collect() };
            let entry_hashes = metas.iter().filter(|meta| entry_ids.contains(&meta.id)).map(|meta| (meta.id.clone(), meta.content_hash.clone())).collect();
            state.current_run = Some(KnowledgeCurrentRunRecord {
                id: id.clone(),
                mode,
                started_at: now.clone(),
                session,
                entry_ids: entry_ids.into_iter().collect(),
                entry_hashes,
                tasks: 0,
                tokens_in: 0,
                tokens_out: 0,
                pid: None,
                pid_start_time: None,
                relink_entry_ids: (!relink_ids.is_empty()).then(|| relink_ids.clone()),
                context_entry_ids: None,
                extra: Map::new(),
            });
            state.pending_entry_ids.clear();
            state.pending_since = None;
            if mode == KnowledgeRunRecordMode::Rebuild {
                state.rebuild_requested = false;
            }
        });
        self.last_change_at.set(None);
        // Persisted BEFORE the child starts: a restart from here on re-runs this run.
        let started = match self.save().await {
            Ok(()) => self.launch(false).await,
            unsaved => unsaved,
        };
        let Err(error) = started else { return Ok(()) };
        // Nothing ran: the entries wait for the retry.
        if self.active.borrow().as_ref().is_some_and(|active| active.run_id == id) {
            return Err(error);
        }
        self.with_state(|state| {
            let entry_ids = state.current_run.take().map(|record| record.entry_ids).unwrap_or_default();
            if mode == KnowledgeRunRecordMode::Rebuild {
                state.rebuild_requested = true;
            } else {
                let relinked: IndexSet<&String> = relink_ids.iter().collect();
                add_pending(state, entry_ids.into_iter().filter(|id| !relinked.contains(id)), true);
            }
            state.pending_since.get_or_insert(now);
        });
        self.pause_for_error(format!("The linking run could not start: {}", error.message()));
        Ok(())
    }
    /// The mode of the next run, or `None` when there is nothing to do.
    fn next_mode(self: &Rc<Self>) -> Option<KnowledgeRunRecordMode> {
        let entries = self.opts.store.list_meta().len();
        let (rebuild, no_session) = self.with_state(|state| (state.rebuild_requested, non_empty(state.session.as_deref()).is_none()))?;
        if rebuild {
            if entries > 0 {
                return Some(KnowledgeRunRecordMode::Rebuild);
            }
            // Nothing to rebuild from; deletes that wait still go below.
            self.with_state(|state| state.rebuild_requested = false);
            self.persist();
        }
        if no_session {
            if entries > 0 {
                return Some(KnowledgeRunRecordMode::Full);
            }
            // Nothing to extract yet: what was pending (deletes of never-linked entries) is moot.
            self.with_state(|state| {
                state.pending_entry_ids.clear();
                state.pending_since = None;
            });
            self.persist();
            return None;
        }
        let (pending, changed_since, entries_at_change) =
            self.with_state(|state| (state.pending_entry_ids.len() as i64, state.schema.changed_since, state.schema.entries_at_change))?;
        // No save waits: a re-link batch, if any (`relink.rs`).
        if pending == 0 {
            return (!self.relink_backlog().is_empty()).then_some(KnowledgeRunRecordMode::Update);
        }
        let threshold = GROW_MIN_ENTRIES.max((GROW_RATIO * entries_at_change as f64).ceil() as i64);
        Some(if changed_since + pending >= threshold { KnowledgeRunRecordMode::GrowSchema } else { KnowledgeRunRecordMode::Update })
    }

    // A run

    /// Resumes the recorded run; a failure is logged as `failed`.
    fn launch_in_background(self: &Rc<Self>, failed: &'static str) {
        let this = self.clone();
        rt::spawn(async move {
            if let Err(error) = this.launch(true).await {
                this.warn(failed, &error);
            }
        })
        .detach();
    }
    /// Starts the recorded run (`current_run`): the first time, or again (`resume`).
    async fn launch(self: &Rc<Self>, resume: bool) -> Result<()> {
        if self.launching.get() || self.loading.get() {
            return Ok(());
        }
        // The graph's files are being copied: the recorded run starts when the copy lets go (`without_runs`).
        if self.runs_held.get() > 0 {
            self.emit_status();
            return Ok(());
        }
        // Tried again now, whoever asked for it: the wait for the error retry is over.
        self.with_state(|state| state.pause.take_if(|pause| pause.reason == KnowledgePauseRecordReason::Error));
        // Another graph links now: the recorded run starts when the turn is free (`turn_free`).
        if !self.take_turn(KnowledgeLinkingTurnKind::Run) {
            self.emit_status();
            return Ok(());
        }
        self.launching.set(true);
        let launched = match self.launch_now(resume).await {
            Err(error) if resume && !self.stopped.get() && self.active.borrow().is_none() => {
                // The run stays recorded: the error retry resumes it.
                self.pause_for_error(format!("The linking run could not be resumed: {}", error.message()));
                Ok(())
            }
            launched => launched,
        };
        self.launching.set(false);
        self.sync_turn();
        launched
    }
    async fn launch_now(self: &Rc<Self>, resume: bool) -> Result<()> {
        self.require_state()?;
        let Some(runtime) = self.opts.runtime.current() else { return Ok(()) };
        if self.active.borrow().is_some() {
            return Ok(());
        }
        // A record that names no session cannot update one: it extracts in full.
        let record = self.with_state(|state| {
            let record = state.current_run.as_mut()?;
            if updates(record.mode) && non_empty(record.session.as_deref()).is_none() {
                record.mode = KnowledgeRunRecordMode::Full;
            }
            Some(record.clone())
        });
        let Some(record) = record.flatten() else { return Ok(()) };
        if resume && self.stop_stale(&record).await == StaleMykgOutcome::Alive {
            // Two myKG processes must never share a session: the run waits for the error retry.
            let pid = record.pid.map_or_else(|| "null".to_owned(), |pid| pid.to_string());
            self.pause_for_error(format!(
                "A myKG process from before the restart (pid {pid}) did not stop, so the run was not started again. It is tried again later."
            ));
            return Ok(());
        }
        let settings = self.opts.settings.get();
        let private = || MkdirOptions { mode: 0o700, ..MkdirOptions::RECURSIVE };
        fs::mkdir(&self.mykg_dir, private()).await?;
        fs::mkdir(&path::join(&[&self.home_dir, "tmp"]), private()).await?;
        fs::mkdir(&self.workers_dir, private()).await?;
        write_mykg_config(&self.mykg_dir, &MykgConfigOptions { concurrency: settings.concurrency, model: settings.model.clone() }).await?;
        let paths = record.session.as_deref().filter(|session| is_mykg_session_name(session)).map(|session| mykg_session_paths(&self.mykg_dir, session));
        let mut mode = record.mode;
        // An update after one that did not succeed starts from the last good run's manifest (`guard_mykg_manifest`).
        if let Some(paths) = paths.as_ref().filter(|_| updates(record.mode)) {
            guard_mykg_manifest(paths).await?;
        }
        // A schema-growth run whose schema already grew since the last run that succeeded (an earlier attempt of this run, or a run that failed after growing it) goes on
        // as a plain update on that schema (`grow_schema_resume`): growing it again would change every prompt the earlier answers are cached under. The old entries whose
        // back-fill was left unfinished are re-extracted in full on the grown schema (out of both manifests until a run succeeds).
        if let Some(paths) = paths.as_ref().filter(|_| mode == KnowledgeRunRecordMode::GrowSchema) {
            let last_good = self.with_state(|state| {
                let good = state.recent_runs.iter().filter(|run| run.outcome == KnowledgeRunRecordOutcome::Ok);
                good.filter_map(|run| non_empty(run.finished_at.as_deref())).max_by(|a, b| str16::compare(a, b)).map(str::to_owned)
            });
            let since = last_good.flatten().unwrap_or_else(|| record.started_at.clone());
            if let GrowSchemaResume::Update { backfill } = grow_schema_resume(paths, &since).await {
                mode = KnowledgeRunRecordMode::Update;
                if !backfill.is_empty() {
                    let dropped = drop_manifest_entries(paths, &backfill).await?;
                    self.info(
                        "knowledge linking: an unfinished schema back-fill is redone in full",
                        json!({ "runId": record.id, "entries": backfill.len(), "dropped": dropped }),
                    );
                }
            }
        }
        // No myKG runs on the session now (a survivor was stopped above): the tasks an earlier process left unanswered go, so workers are only handed what the new one asks
        // for (`inbox.rs`).
        if let Some(paths) = &paths {
            let cleared = clear_unanswered_tasks(&paths.intermediate).await?;
            if !cleared.is_empty() {
                self.info("knowledge linking: cleared tasks an earlier myKG process left unanswered", json!({ "runId": record.id, "tasks": cleared.len() }));
            }
        }
        // A re-link batch: its manifest keys and cached answers go, so myKG extracts it again with context.
        let relink_ids = record.relink_entry_ids.as_deref().unwrap_or_default();
        if let Some(paths) = paths.as_ref().filter(|_| !relink_ids.is_empty() && updates(record.mode)) {
            self.prepare_relink(paths, relink_ids, &record.id).await?;
        }
        // The daemon began stopping, or the plugin went off, meanwhile: the run stays recorded for later.
        if !self.can_run() || self.active.borrow().is_some() {
            return Ok(());
        }

        let broker = InboxBroker::new(InboxBrokerOptions {
            logger: self.opts.logger.clone(),
            context_for: self.opts.graph_view.clone().map(|view| {
                let (this, run_id) = (self.this.clone(), record.id.clone());
                let shown = move |entry_id: &str| {
                    if let Some(this) = this.upgrade() {
                        this.context_shown(&run_id, entry_id);
                    }
                };
                link_context_provider(self.opts.store.clone(), view, Some(Rc::new(shown)))
            }),
            system_prompt_for: self.opts.system_prompt_for.clone(),
            // An answer myKG would fail its batch on is redone by the chat (`pass2_answer_problem`).
            validate: Some(Rc::new(|step, value, _| if step == "pass2" { pass2_answer_problem(value) } else { None })),
            ..InboxBrokerOptions::new(self.opts.clock.clone())
        });
        let run = MykgRun::new(
            MykgRunSpec {
                runtime,
                mykg_dir: self.mykg_dir.clone(),
                home_dir: self.home_dir.clone(),
                input_dir: self.opts.store.mykg_input_dir().to_owned(),
                mode: api_mode(mode),
                session: record.session.clone(),
            },
            MykgRunDeps { spawn: self.opts.spawn.clone(), ..MykgRunDeps::new(self.opts.clock.clone()) },
        )?;
        let active = Rc::new_cyclic(|active: &Weak<ActiveRun>| {
            let (this, run_id, active) = (self.this.clone(), record.id.clone(), active.clone());
            let on_event = move |event| {
                if let Some(this) = this.upgrade() {
                    this.on_pool_event(&run_id, active.upgrade().as_deref(), event);
                }
            };
            ActiveRun {
                run_id: record.id.clone(),
                mode: record.mode,
                ended_record: RefCell::default(),
                run: run.clone(),
                pool: WorkerPool::new(self.pool_options(&broker, &record.id, settings.concurrency, Rc::new(on_event))),
                broker: broker.clone(),
                progress_timer: RefCell::default(),
                step: RefCell::new(if resume { "resuming" } else { "starting" }.to_owned()),
                progress: Cell::new(None),
                pool_pause: RefCell::default(),
                max_workers: mykg_max_workers(settings.concurrency),
                stop_reason: RefCell::default(),
                finished: Deferred::new(),
            }
        });
        self.active.replace(Some(active.clone()));
        self.clear_timer();
        self.starts_at.set(None);

        broker.events.answered.on({
            let (this, run_id) = (self.this.clone(), record.id.clone());
            move |_| {
                let Some(this) = this.upgrade() else { return };
                this.with_run(&run_id, |record| record.tasks += 1);
                this.persist();
                this.emit_status();
            }
        });
        run.on_session({
            let (this, active) = (self.this.clone(), Rc::downgrade(&active));
            Rc::new(move |session| {
                let (Some(this), Some(active)) = (this.upgrade(), active.upgrade()) else { return };
                this.with_run(&active.run_id, |record| record.session = Some(session.to_owned()));
                if !updates(active.mode) {
                    this.with_state(|state| state.resume_session = Some(session.to_owned()));
                }
                this.persist();
                let session = session.to_owned();
                rt::spawn(async move { this.attach_inbox(&active, &session).await }).detach();
            })
        });
        let pid = run.pid();
        self.with_run(&record.id, |record| record.pid = pid);
        // With its start time, so a later daemon never signals another process that reused the pid.
        let start_time = match pid {
            Some(pid) => self.probe().start_time(pid).await,
            None => None,
        };
        self.with_run(&record.id, |record| record.pid_start_time = start_time);
        self.persist();
        // Chats from before a restart first, so no new chat is started beside one that still works.
        if resume {
            let working = |worker: &&KnowledgeWorkerRecord| worker.run_id == record.id && worker.state == KnowledgeWorkerRecordState::Running;
            let workers: Vec<KnowledgeWorkerRecord> = self.with_state(|state| state.workers.iter().filter(working).cloned().collect()).unwrap_or_default();
            active.pool.adopt(&workers).await;
        }
        let session = self.read_record(&active, |record| record.session.clone()).flatten();
        if let Some(session) = non_empty(session.as_deref()) {
            self.attach_inbox(&active, session).await;
        }
        self.schedule_progress(&active);
        self.emit_status();
        self.record_when_done(active);
        // The settings moved while the child was being prepared: applied now (more chats may relaunch it).
        if self.opts.settings.get().concurrency != settings.concurrency {
            self.on_environment_changed();
        }
        Ok(())
    }
    /// Records the run once its child ended, then goes on (a relaunch, the next run).
    fn record_when_done(self: &Rc<Self>, active: Rc<ActiveRun>) {
        let this = self.clone();
        rt::spawn(async move {
            rt::promise::tick().await;
            let result = active.run.done.clone().await;
            if let Err(error) = this.finish(&active, result).await {
                this.warn("knowledge linking: recording a run failed", &error);
                // Still recorded as in flight: the error retry resumes it, which records its end again.
                if !this.stopped.get() && this.current_run().is_some_and(|current| current.id == active.run_id) {
                    this.pause_for_error(format!("The linking run's end could not be recorded: {}", error.message()));
                }
            }
            if this.is_active(&active) {
                this.active.replace(None);
            }
            active.finished.resolve(());
            let stopped_for = active.stop_reason.borrow().clone();
            // Relaunched for more chats: the same run again, before the turn could go to another graph.
            if stopped_for == Some(StopReason::Relaunch) && this.current_run().is_some() && this.can_run() {
                this.launch_in_background("knowledge linking: relaunching the run failed");
                return;
            }
            // The next graph's run goes before this graph's next one.
            this.sync_turn();
            if stopped_for != Some(StopReason::Detach) {
                this.schedule();
                this.emit_status();
            }
        })
        .detach();
    }
    fn pool_options(&self, broker: &Rc<InboxBroker>, run_id: &str, concurrency: i64, on_event: Rc<dyn Fn(WorkerPoolEvent)>) -> WorkerPoolOptions {
        WorkerPoolOptions {
            port: self.opts.workers.clone(),
            broker: broker.clone(),
            run_id: run_id.to_owned(),
            concurrency,
            clock: self.opts.clock.clone(),
            on_event,
            logger: self.opts.logger.clone(),
        }
    }
    async fn attach_inbox(&self, active: &ActiveRun, session: &str) {
        if let Err(error) = active.broker.attach(&mykg_session_paths(&self.mykg_dir, session).intermediate).await {
            self.warn("knowledge linking: the inbox could not be watched", &error);
        }
        active.pool.reconcile();
    }
    fn schedule_progress(self: &Rc<Self>, active: &Rc<ActiveRun>) {
        let (this, run) = (self.clone(), active.clone());
        let refresh = move || {
            run.progress_timer.replace(None);
            if !this.is_active(&run) {
                return;
            }
            rt::spawn(async move {
                this.refresh_progress(&run).await;
                if this.is_active(&run) {
                    this.schedule_progress(&run);
                }
            })
            .detach();
        };
        let timer = self.opts.clock.set_timeout(Box::new(refresh), PROGRESS_MS);
        active.progress_timer.replace(Some(timer));
    }
    async fn refresh_progress(&self, active: &ActiveRun) {
        let session = self.read_record(active, |record| record.session.clone()).flatten();
        let Some(session) = non_empty(session.as_deref()) else { return };
        let progress = read_mykg_progress(&mykg_session_paths(&self.mykg_dir, session).intermediate).await;
        let counts = active.broker.counts();
        let step = progress.step.unwrap_or_else(|| active.step.borrow().clone());
        let answered = || (counts.known > 0).then(|| KnowledgeLinkingProgress { done: counts.known - counts.pending - counts.leased, total: counts.known });
        let value = progress.pass2.map(|pass2| KnowledgeLinkingProgress { done: pass2.done, total: pass2.total }).or_else(answered);
        if step != *active.step.borrow() || value != active.progress.get() {
            active.step.replace(step);
            active.progress.set(value);
            self.emit_status();
        }
    }
    fn on_pool_event(&self, run_id: &str, active: Option<&ActiveRun>, event: WorkerPoolEvent) {
        if self.state.borrow().is_none() {
            return;
        }
        let pause = |pause| {
            if let Some(active) = active {
                active.pool_pause.replace(pause);
            }
        };
        match event {
            WorkerPoolEvent::Worker { record } => self.keep_worker(record),
            WorkerPoolEvent::Tokens { tokens, .. } => {
                self.with_run(run_id, |record| {
                    record.tokens_in += tokens.r#in;
                    record.tokens_out += tokens.out;
                });
                let now = self.now();
                self.with_state(|state| add_tokens(state, now, tokens));
            }
            WorkerPoolEvent::Paused(why) => pause(Some(why)),
            WorkerPoolEvent::Resumed => pause(None),
            WorkerPoolEvent::Error { message } => {
                if let Some(active) = active {
                    active.stop_with(StopReason::Error(message));
                    active.pool.stop().detach();
                    active.run.cancel();
                }
            }
        }
        self.persist();
        self.emit_status();
    }
    /// A worker chat's record: its earlier one replaced, or first in the list.
    fn keep_worker(&self, record: KnowledgeWorkerRecord) {
        self.with_state(|state| {
            match state.workers.iter_mut().find(|worker| worker.session_id == record.session_id) {
                Some(known) => *known = record,
                None => state.workers.insert(0, record),
            }
            state.workers.truncate(KNOWLEDGE_RECENT_WORKERS_MAX);
        });
    }
    async fn finish(self: &Rc<Self>, active: &ActiveRun, result: MykgRunResult) -> Result<()> {
        if let Some(timer) = active.progress_timer.take() {
            timer.cancel();
        }
        let stopped_for = active.stop_reason.borrow().clone();
        match &stopped_for {
            Some(StopReason::Detach) => {
                active.broker.dispose();
                return Ok(());
            }
            Some(StopReason::Relaunch) => {
                // The run stays recorded; its chats end (their tokens counted) and the relaunch starts new ones.
                active.broker.finish(KnowledgeWorkerDoneReason::RunCancelled);
                active.pool.settle(SETTLE_MS).await;
                active.broker.dispose();
                return Ok(());
            }
            _ => {}
        }
        self.require_state()?;
        let mut error: Option<String> = None;
        let mut session: Option<String> = None;
        let mut outcome = match (stopped_for, result) {
            (Some(StopReason::Error(message)), _) => {
                error = Some(message);
                KnowledgeRunRecordOutcome::Failed
            }
            (Some(StopReason::Cancel), _) | (_, MykgRunResult::Cancelled { .. }) => KnowledgeRunRecordOutcome::Cancelled,
            (_, MykgRunResult::Failed { error: why, .. }) => {
                error = Some(why);
                KnowledgeRunRecordOutcome::Failed
            }
            (_, MykgRunResult::Ok { session: extracted }) => {
                session = Some(extracted);
                KnowledgeRunRecordOutcome::Ok
            }
        };
        let cancelled = outcome == KnowledgeRunRecordOutcome::Cancelled;
        active.broker.finish(if cancelled { KnowledgeWorkerDoneReason::RunCancelled } else { KnowledgeWorkerDoneReason::RunFinished });
        active.pool.settle(SETTLE_MS).await;
        active.broker.dispose();

        let Some(record) = self.read_record(active, Clone::clone) else { return Ok(()) };
        // Only entries still as the run saw them get a verdict; one edited mid-run (it is pending again already: the pending set was emptied when the run started) is
        // linked by the next run. The pending set also catches an edit of the header line (title, author…), which leaves the body's content_hash as it was.
        let changed_meanwhile: IndexSet<String> = self.with_state(|state| state.pending_entry_ids.iter().cloned().collect()).unwrap_or_default();
        let store = &self.opts.store;
        let (mut existing, mut edited_meanwhile) = (Vec::new(), Vec::new());
        for id in &record.entry_ids {
            let Some(meta) = store.get_meta(id) else { continue };
            let edited = record.entry_hashes.get(id).is_some_and(|hash| *hash != meta.content_hash);
            if edited {
                edited_meanwhile.push(id.clone());
            } else if !changed_meanwhile.contains(id) {
                existing.push(id.clone());
            }
        }
        let now = self.now_iso();
        self.with_state(|state| wait_for_next_run(state, edited_meanwhile, &now));
        let relink_only: IndexSet<String> = record.relink_entry_ids.iter().flatten().cloned().collect();
        if let Some(session) = non_empty(session.as_deref()).filter(|_| outcome == KnowledgeRunRecordOutcome::Ok) {
            let paths = mykg_session_paths(&self.mykg_dir, session);
            if let Err(load_error) = self.opts.graph.load(&paths.output).await {
                outcome = KnowledgeRunRecordOutcome::Failed;
                error = Some(format!("The graph myKG wrote could not be loaded: {}", load_error.message()));
            } else {
                self.record_links(&record, session, &paths, &existing, &relink_only).await?;
            }
        }
        // A re-link batch that did not land stays with the re-linker (`relink.prepared`): its entries keep their link state and the graph they are in, and are neither pending
        // nor failed.
        if outcome == KnowledgeRunRecordOutcome::Failed {
            let failed_entries: Vec<String> = existing.iter().filter(|id| !relink_only.contains(*id)).cloned().collect();
            if !failed_entries.is_empty() {
                store.set_link_state(&failed_entries, KnowledgeLinkState::Failed).await?;
            }
            let at = self.now();
            let message = error.clone().unwrap_or_else(|| "The linking run failed.".to_owned());
            self.with_state(|state| fail_until_retry(state, message, at));
        }
        if outcome != KnowledgeRunRecordOutcome::Ok {
            // myKG deleted `output/` when it started: the last good graph goes back, so a failed or stopped run never leaves the graph (or a restart's load, or an export)
            // without concepts.
            if let Some(paths) = self.session_paths()
                && let Err(restore_error) = restore_good_graph(&paths).await
            {
                self.warn("knowledge linking: the good graph could not be put back", &restore_error);
            }
            let now = self.now_iso();
            self.with_state(|state| {
                // Linked by the next run (a rebuild's whole corpus is the next rebuild's again).
                if record.mode == KnowledgeRunRecordMode::Rebuild {
                    state.rebuild_requested = true;
                } else {
                    add_pending(state, record.entry_ids.iter().filter(|id| !relink_only.contains(*id)).cloned(), true);
                }
                if !state.pending_entry_ids.is_empty() {
                    state.pending_since.get_or_insert(now);
                }
            });
        }
        let finished_at = self.now();
        let finished = iso(finished_at);
        let backlog = self.relink_backlog().len();
        let counted = self.read_record(active, Clone::clone).unwrap_or(record);
        let elapsed = finished_at.get_time() - date::parse(&counted.started_at);
        let summary = KnowledgeRunRecord {
            id: counted.id.clone(),
            mode: counted.mode,
            started_at: counted.started_at.clone(),
            finished_at: Some(finished.clone()),
            // `Math.max(0, NaN)` is NaN, null on disk.
            duration_ms: (!elapsed.is_nan()).then(|| elapsed.max(0.0)),
            entries: counted.entry_ids.len() as i64,
            tasks: counted.tasks,
            tokens_in: counted.tokens_in,
            tokens_out: counted.tokens_out,
            outcome,
            error,
            extra: Map::new(),
        };
        let ended = json!({ "runId": counted.id, "mode": counted.mode.as_str(), "outcome": outcome.as_str(), "tasks": counted.tasks });
        self.with_state(|state| {
            reset_relink_wave(&mut state.relink, backlog);
            state.recent_runs.retain(|run| run.id != counted.id);
            state.recent_runs.insert(0, summary);
            state.recent_runs.truncate(KNOWLEDGE_RECENT_RUNS_MAX);
            end_workers(state, &finished, |worker| worker.run_id == counted.id);
            state.current_run = None;
        });
        active.ended_record.replace(Some(counted));
        self.save().await?;
        self.info("knowledge linking: run ended", ended);
        Ok(())
    }
    /// A run's graph was loaded: its entries' verdicts, its session and what the next runs read of it.
    async fn record_links(
        self: &Rc<Self>,
        record: &KnowledgeCurrentRunRecord,
        session: &str,
        paths: &MykgSessionPaths,
        existing: &[String],
        batch: &IndexSet<String>,
    ) -> Result<()> {
        let store = &self.opts.store;
        let failed: IndexSet<String> = read_failed_entry_ids(&paths.intermediate).await.into_iter().collect();
        // An entry myKG's manifest does not list was never ingested (a resumed full run or rebuild skips ingest): it is not in the graph, so it waits for the next run
        // instead.
        let ingested = read_manifest_entry_ids(&paths.intermediate).await;
        let (in_graph, missing): (Vec<String>, Vec<String>) = existing.iter().cloned().partition(|id| ingested.as_ref().is_none_or(|ingested| ingested.contains(id)));
        let now = self.now_iso();
        self.with_state(|state| wait_for_next_run(state, missing, &now));
        let (not_linked, linked): (Vec<String>, Vec<String>) = in_graph.iter().cloned().partition(|id| failed.contains(id));
        let _ = commit_mykg_manifest(paths).await;
        // The graph just loaded is the one a run that fails later, or a restart, falls back to.
        if let Err(save_error) = save_good_graph(paths).await {
            self.warn("knowledge linking: the good graph could not be kept", &save_error);
        }
        if !linked.is_empty() {
            store.set_link_state(&linked, KnowledgeLinkState::Linked).await?;
        }
        if !not_linked.is_empty() {
            store.set_link_state(&not_linked, KnowledgeLinkState::Failed).await?;
        }
        // Only the entries whose task was shown neighbour context were linked with it.
        let with_context: IndexSet<&String> = record.context_entry_ids.iter().flatten().collect();
        let context_linked: Vec<String> = linked.iter().filter(|id| with_context.contains(id)).cloned().collect();
        if !context_linked.is_empty()
            && let Err(context_error) = store.set_link_context(&context_linked, LINK_CONTEXT_VERSION).await
        {
            self.warn("knowledge linking: the linking-context version could not be recorded", &context_error);
        }
        // Each re-link is recorded at its version and content hash (never repeated for the same reason); one whose extraction failed is retried a bounded number of times.
        let settled = |id: &String| SettledRelink {
            id: id.clone(),
            content_hash: record.entry_hashes.get(id).cloned().or_else(|| Some(store.get_meta(id)?.content_hash.clone())).unwrap_or_default(),
            failed: failed.contains(id),
        };
        let settled: Vec<SettledRelink> = in_graph.iter().filter(|id| batch.contains(*id)).map(settled).collect();
        let given_up = self.with_state(|state| record_relink_attempts(&mut state.relink, &settled)).unwrap_or_default();
        if !given_up.is_empty() {
            let title = |id: &String| format!("\"{}\"", store.get_meta(id).map_or_else(|| id.clone(), |meta| meta.title.clone()));
            let names = given_up.iter().map(title).collect::<Vec<_>>().join(", ");
            let (what, they) = if given_up.len() == 1 { ("an entry".to_owned(), "it is") } else { (format!("{} entries", given_up.len()), "they are") };
            let error = KnowledgeLastErrorRecord {
                message: format!(
                    "Re-linking with neighbour context failed {} times for {what} ({names}): {they} left out of the graph until edited or rebuilt.",
                    RELINK_RETRIES_MAX + 1
                ),
                at: self.now_iso(),
                extra: Map::new(),
            };
            self.with_state(|state| state.last_error = Some(error));
            self.warn_with("knowledge linking: re-linking gave up on entries", json!({ "entries": given_up }));
        }
        let stored: IndexSet<String> = store.list_meta().iter().map(|meta| meta.id.clone()).collect();
        let entries = stored.len() as i64;
        let batch_ids: Vec<String> = batch.iter().cloned().collect();
        let previous = self.with_state(|state| {
            settle_relink(&mut state.relink, &in_graph, &batch_ids, &|id| stored.contains(id));
            let previous = state.session.replace(session.to_owned());
            state.resume_session = None;
            if record.mode == KnowledgeRunRecordMode::Update {
                // Re-linked entries are not new content: they never count toward schema growth.
                let relinked = record.relink_entry_ids.as_ref().map_or(0, Vec::len);
                state.schema.changed_since += record.entry_ids.len().saturating_sub(relinked) as i64;
            } else {
                state.schema = KnowledgeSchemaGrowthRecord { entries_at_change: entries, changed_since: 0, extra: Map::new() };
            }
            state.pause = None;
            previous
        });
        if let Some(previous) = previous.flatten().filter(|previous| record.mode == KnowledgeRunRecordMode::Rebuild && previous != session && is_mykg_session_name(previous)) {
            // The old session's copy of every entry and its answers are not needed any more.
            let _ = fs::rm(&mykg_session_paths(&self.mykg_dir, &previous).root, RmOptions { recursive: true, ..RmOptions::FORCE }).await;
        }
        self.after_graph_load().await;
        Ok(())
    }

    // Phase 2: re-linking, link gaps, pair checks

    /// Entries still to re-link (`relink.rs` `relink_backlog`); none without `graph_view`. The store and the index only read here: they never call linking back.
    fn relink_backlog(&self) -> Vec<String> {
        let Some(view) = &self.opts.graph_view else { return Vec::new() };
        if self.state.borrow().is_none() {
            return Vec::new();
        }
        let index = view.vectors();
        let ready = context_ready(Some(&**view));
        let relink = self.opts.settings.get().relink;
        let state = self.state.borrow();
        let Some(state) = &*state else { return Vec::new() };
        let pending: IndexSet<String> = state.pending_entry_ids.iter().cloned().collect();
        relink_backlog(&state.relink, &self.opts.store, &pending, ready, &|id| index.entry_vector(id).is_some(), relink)
    }
    /// A task of the run was shown neighbour context for this entry (`link_context_provider`): persisted with the run.
    fn context_shown(&self, run_id: &str, entry_id: &str) {
        let added = self.with_run(run_id, |record| {
            let ids = record.context_entry_ids.get_or_insert_default();
            let new = !ids.iter().any(|id| id == entry_id);
            if new {
                ids.push(entry_id.to_owned());
            }
            new
        });
        if added == Some(true) {
            self.persist();
        }
    }
    /// Before a run with a re-link batch spawns its child: drop the batch's manifest keys, clear the cached answers of entries not prepared before, and persist them as
    /// prepared (`relink.rs`).
    async fn prepare_relink(&self, paths: &MykgSessionPaths, batch: &[String], run_id: &str) -> Result<()> {
        self.require_state()?;
        let fresh: IndexSet<String> = self
            .with_state(|state| {
                let prepared: IndexSet<&String> = state.relink.prepared.iter().collect();
                batch.iter().filter(|id| !prepared.contains(id)).cloned().collect()
            })
            .unwrap_or_default();
        // Every mirror: a task's document belongs to the one entry it is exactly (`context.rs`).
        let locator = EntryDocumentLocator::new(self.opts.store.clone());
        let owns = |document: &str| locator.locate(document).is_some_and(|id| fresh.contains(&id));
        if !fresh.is_empty() {
            locator.load().await;
        }
        let cleared = prepare_relink_batch(paths, batch, if fresh.is_empty() { None } else { Some(&owns) }).await?;
        self.with_state(|state| {
            let prepared: IndexSet<String> = std::mem::take(&mut state.relink.prepared).into_iter().chain(batch.iter().cloned()).collect();
            state.relink.prepared = prepared.into_iter().collect();
        });
        self.save().await?;
        self.info(
            "knowledge linking: re-linking entries with neighbour context",
            json!({ "runId": run_id, "entries": batch.len(), "answersCleared": cleared.len() }),
        );
        Ok(())
    }
    /// After linking loaded a graph: link gaps are queued, and a pair-check round is due.
    async fn after_graph_load(&self) {
        if self.opts.graph_view.is_none() {
            return;
        }
        self.pair_round_due.set(true);
        self.round_answered.borrow_mut().clear();
        // (TS logs a scan that throws; this one cannot fail.)
        self.scan_link_gaps().await;
    }
    /// `find_link_gaps` over every linked entry; both entries of each new pair join the gap queue (`relink.rs`).
    async fn scan_link_gaps(&self) {
        let Some(view) = self.opts.graph_view.as_ref().filter(|_| self.state.borrow().is_some()) else { return };
        let index = view.vectors();
        let Some(thresholds) = index.thresholds() else { return };
        // Nothing the scan reads moved since the last one (the vectors and the graph's content): it would find the same pairs, all recorded already. A new scan runs after
        // either moves.
        let key = view.graph_revision().map(|revision| json::stringify(&json!([index.model_id(), index.generation(), thresholds.strong, revision])));
        if key.is_some() && key == *self.last_gap_scan.borrow() {
            return;
        }
        let store = &self.opts.store;
        let added = queue_link_gaps(
            &|change| {
                self.with_state(|state| change(&mut state.relink));
            },
            QueueLinkGapsOptions {
                ids: &self.linked_ids(),
                index: &*index,
                concepts_of: &|id| view.concepts_of(id).iter().map(|concept| link_gap_concept_key(&concept.name)).collect(),
                hash_of: &|id| store.get_meta(id).map(|meta| meta.content_hash.clone()),
                minimum: thresholds.strong,
            },
        )
        .await;
        if !added.is_empty() {
            self.info("knowledge linking: link gaps queued for re-linking", json!({ "entries": added.len() }));
        }
        self.last_gap_scan.replace(key);
        self.persist();
    }
    fn linked_ids(&self) -> Vec<String> {
        self.opts.store.list_meta().iter().filter(|meta| meta.link_state == KnowledgeLinkState::Linked).map(|meta| meta.id.clone()).collect()
    }
    /// Linking has nothing to do (no run, nothing pending or to re-link, no error): pair checks may use the workers.
    fn idle_for_pair_checks(&self) -> bool {
        let nothing_waits = self.state.borrow().as_ref().is_some_and(|state| {
            state.session.is_some() && state.current_run.is_none() && !state.rebuild_requested && state.pending_entry_ids.is_empty() && state.pause.is_none()
        });
        nothing_waits
            && context_ready(self.opts.graph_view.as_deref())
            && self.can_run()
            && self.active.borrow().is_none()
            && !self.starting.get()
            && !self.launching.get()
            && self.timer.borrow().is_none()
            && self.relink_backlog().is_empty()
    }
    /// The chats of a pair-check round a previous daemon process left running (it crashed: a clean stop ends the round): each is interrupted, its usage counted, and closed;
    /// their records are marked done. In the background, so a start never waits on a chat.
    async fn close_orphan_pair_workers(self: &Rc<Self>) -> Result<()> {
        self.require_state()?;
        let orphan = |worker: &&KnowledgeWorkerRecord| worker.run_id.starts_with("kp_") && worker.state == KnowledgeWorkerRecordState::Running;
        let orphans: Vec<String> =
            self.with_state(|state| state.workers.iter().filter(orphan).map(|worker| worker.session_id.clone()).collect()).unwrap_or_default();
        if orphans.is_empty() {
            return Ok(());
        }
        rt::promise::all_settled(orphans.iter().cloned().map(|session_id| {
            let this = self.clone();
            async move {
                let port = &this.opts.workers;
                port.interrupt(&session_id).await;
                let tokens = port.usage(&session_id).await.unwrap_or_default();
                port.stop(&session_id).await;
                if tokens.r#in > 0 || tokens.out > 0 {
                    let now = this.now();
                    this.with_state(|state| add_tokens(state, now, tokens));
                }
            }
        }))
        .await;
        let at = self.now_iso();
        self.with_state(|state| end_workers(state, &at, |worker| orphans.contains(&worker.session_id)));
        self.info("knowledge linking: closed pair-check chats a previous daemon left", json!({ "chats": orphans.len() }));
        self.persist();
        self.emit_status();
        Ok(())
    }
    /// A round task source has new work: a round is due, started now if linking is idle.
    fn round_work_arrived(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        self.pair_round_due.set(true);
        self.pair_round_in_background();
    }
    fn pair_round_in_background(self: &Rc<Self>) {
        let this = self.clone();
        rt::spawn(async move {
            if let Err(error) = this.maybe_start_pair_round().await {
                this.warn("knowledge linking: a pair-check round could not start", &error);
            }
        })
        .detach();
    }
    /// The round task sources by step.
    fn round_sources(&self) -> IndexMap<String, Rc<dyn KnowledgeRoundTaskSource>> {
        self.opts.round_tasks.iter().map(|source| (source.step().to_owned(), source.clone())).collect()
    }
    /// Starts a round when one is due and linking is idle (see the module header): up to [`PAIR_CHECK_MAX_PER_RUN`] pair checks, then each round task source's own capped
    /// tasks.
    async fn maybe_start_pair_round(self: &Rc<Self>) -> Result<()> {
        if !self.pair_round_due.get() || self.pair_round.borrow().is_some() || self.pair_starting.get() || !self.idle_for_pair_checks() {
            return Ok(());
        }
        let Some(view) = self.opts.graph_view.clone() else { return Ok(()) };
        // Vectors are still being computed after a start: wait for the next chance.
        if view.vectors().embedded_ids().is_empty() {
            return Ok(());
        }
        // Another graph does LLM work, or one's run waits: this round starts when the turn is free (`turn_free`).
        if !self.take_turn(KnowledgeLinkingTurnKind::Round) {
            return Ok(());
        }
        self.round_yielded.set(false);
        self.pair_starting.set(true);
        let started = self.put_pair_round_together(&view).await;
        self.pair_starting.set(false);
        self.sync_turn();
        // Work that arrived while this one was being put together and did not start a round: try once more.
        if self.pair_round_due.get() && self.pair_round.borrow().is_none() && !self.stopped.get() {
            let this = self.clone();
            rt::spawn(async move {
                rt::promise::tick().await;
                this.pair_round_in_background();
            })
            .detach();
        }
        started
    }
    async fn put_pair_round_together(self: &Rc<Self>, view: &Rc<dyn KnowledgeLinkGraphView>) -> Result<()> {
        self.pair_round_due.set(false);
        harvest_pair_check_inbox(&self.pair_inbox_dir, &*self.pair_checks, &self.round_sources(), &IndexSet::new()).await?;
        let store = &self.opts.store;
        // Entries of checks on an older input that saw a cut body: such a check is asked again once.
        let mut long_bodies: IndexSet<String> = IndexSet::new();
        for id in self.pair_checks.recheck_entry_ids() {
            let entry = store.get_entry(&id).await.ok().flatten();
            if entry.is_some_and(|entry| str16::len(str16::trim(&entry.body)) > PAIR_CHECK_V1_BODY_CHARS) {
                long_bodies.insert(id);
            }
        }
        let candidates = pair_check_candidates(PairCheckCandidatesOptions {
            ids: &self.linked_ids(),
            view: &**view,
            hash_of: &|id| store.get_meta(id).map(|meta| meta.content_hash.clone()),
            entry_of: Some(&|id| {
                store.get_meta(id).map(|meta| PairCheckEntryInfo {
                    kind: meta.kind.clone(),
                    title: Some(meta.title.clone()),
                    author: meta.author.clone(),
                    handle: meta.handle.clone(),
                })
            }),
            body_of: Some(&|id| {
                let (store, id) = (store.clone(), id.to_owned());
                Box::pin(async move { Ok(store.get_entry(&id).await?.map(|entry| entry.body)) })
            }),
            // A pair rounds gave up on (no acceptable answer in several rounds) is not asked again, nor one answered since the graph loaded.
            is_checked: &|pair, reason| {
                self.pair_checks.is_checked(pair, Some(&|id| long_bodies.contains(id)), Some(reason)) || self.is_settled(&pair_check_item_key(pair))
            },
            recheck: &self.pair_checks.recheck_pairs(),
            limit: PAIR_CHECK_MAX_PER_RUN,
        })
        .await;
        if !self.idle_for_pair_checks() {
            return Ok(());
        }
        let mut tasks: IndexMap<String, RoundItem> = IndexMap::new();
        for candidate in candidates {
            let sides = rt::promise::all([candidate.a.clone(), candidate.b.clone()].map(|id| {
                let store = store.clone();
                async move { store.get_entry(&id).await }
            }));
            let mut sides = sides.await?.into_iter().flatten();
            let (Some(a), Some(b)) = (sides.next(), sides.next()) else { continue };
            if a.meta.content_hash != candidate.hash_a || b.meta.content_hash != candidate.hash_b {
                continue;
            }
            let pair = candidate.pair;
            let (concepts_a, concepts_b) = (view.concepts_of(&a.meta.id), view.concepts_of(&b.meta.id));
            let entries = PairCheckTaskEntries { a: PairCheckSide::of(&a, &concepts_a), b: PairCheckSide::of(&b, &concepts_b), focus: &candidate.focus };
            let id = write_pair_check_task(&self.pair_inbox_dir, &pair, entries, self.now()).await?;
            let (key, label) = (pair_check_item_key(&pair), format!("{PAIR_CHECK_STEP} {} {}", pair.a, pair.b));
            tasks.insert(id, RoundItem { key, label, kind: RoundItemKind::Pair(pair) });
        }
        for source in &self.opts.round_tasks {
            if !self.idle_for_pair_checks() {
                break;
            }
            let this = self.clone();
            let skip = move |task: &KnowledgeRoundTask| this.is_settled(&round_task_id(&task.label, &task.system, &task.user));
            let items = match source.tasks(KnowledgeRoundTaskOptions { skip: Some(Rc::new(skip)) }).await {
                Ok(items) => items,
                Err(error) => {
                    self.warn_with("knowledge linking: a round task source failed", json!({ "step": source.step(), "error": error.to_string() }));
                    Vec::new()
                }
            };
            for item in items {
                let id = write_round_task(&self.pair_inbox_dir, source.step(), &item, self.now()).await?;
                let key = round_task_id(&item.label, &item.system, &item.user);
                tasks.insert(id, RoundItem { key, label: item.label, kind: RoundItemKind::Source { source: source.clone(), payload: item.payload } });
            }
        }
        if tasks.is_empty() || !self.idle_for_pair_checks() || self.round_yielded.get() {
            for id in tasks.keys() {
                remove_pair_check_task(&self.pair_inbox_dir, id).await?;
            }
            return Ok(());
        }
        self.start_pair_round(tasks).await;
        Ok(())
    }
    /// Rounds gave up on this item, or it was answered since the last graph load.
    fn is_settled(&self, item_key: &str) -> bool {
        self.pair_checks.gave_up(item_key) || self.round_answered.borrow().contains(item_key)
    }
    async fn start_pair_round(self: &Rc<Self>, tasks: IndexMap<String, RoundItem>) {
        let tasks = Rc::new(tasks);
        let broker = InboxBroker::new(InboxBrokerOptions {
            logger: self.opts.logger.clone(),
            // One task no chat can answer is handed out no more before it ends the pool (3 failures in a row).
            max_give_ups_per_task: Some(ROUND_TASK_MAX_GIVE_UPS),
            validate: Some({
                let tasks = tasks.clone();
                Rc::new(move |step, value, task_id| match tasks.get(task_id).map(|item| &item.kind) {
                    Some(RoundItemKind::Source { source, payload }) => source.validate(value, payload),
                    _ if step == PAIR_CHECK_STEP => validate_pair_check_answer(value),
                    _ => None,
                })
            }),
            ..InboxBrokerOptions::new(self.opts.clock.clone())
        });
        let id = mint_id("kp_");
        let concurrency = self.opts.settings.get().concurrency;
        let round = Rc::new_cyclic(|round: &Weak<PairRound>| {
            let (this, round) = (self.this.clone(), round.clone());
            let on_event = move |event| {
                if let Some(this) = this.upgrade() {
                    this.on_pair_pool_event(round.upgrade().as_ref(), event);
                }
            };
            PairRound {
                pool: WorkerPool::new(self.pool_options(&broker, &id, concurrency, Rc::new(on_event))),
                id,
                broker: broker.clone(),
                tasks: tasks.clone(),
                recordings: RefCell::default(),
                recorded: RefCell::default(),
                ending: Cell::new(false),
                drained: Cell::new(false),
                ended: RefCell::new(Promise::resolved(())),
            }
        });
        self.pair_round.replace(Some(round.clone()));
        broker.events.answered.on({
            let (this, round) = (self.this.clone(), Rc::downgrade(&round));
            move |answered| {
                if let (Some(this), Some(round)) = (this.upgrade(), round.upgrade()) {
                    this.record_round_answer(&round, &answered.task_id, &answered.answer);
                    this.end_if_drained(&round);
                }
            }
        });
        // A task the chats kept giving up on is out of the round: the rest go on, and it may have been the last.
        broker.events.abandoned.on({
            let (this, round) = (self.this.clone(), Rc::downgrade(&round));
            move |_| {
                if let (Some(this), Some(round)) = (this.upgrade(), round.upgrade()) {
                    this.end_if_drained(&round);
                }
            }
        });
        if let Err(error) = broker.attach(&self.pair_inbox_dir).await {
            self.warn("knowledge linking: the pair-check inbox could not be watched", &error);
            self.end_pair_round(&round, false);
            return;
        }
        let mut counts: IndexMap<&str, i64> = IndexMap::new();
        for item in tasks.values() {
            *counts.entry(item.step()).or_default() += 1;
        }
        self.info("knowledge linking: pair checks started", json!({ "roundId": round.id, "tasks": counts }));
        round.pool.reconcile();
        self.emit_status();
    }
    /// The last task answered or handed out no more: the round ends drained (unless it was ending already).
    fn end_if_drained(self: &Rc<Self>, round: &Rc<PairRound>) {
        let counts = round.broker.counts();
        if counts.pending + counts.leased > 0 {
            return;
        }
        if !round.ending.get() {
            round.drained.set(true);
        }
        self.end_pair_round(round, false);
    }
    /// Records an accepted answer, then removes its task's files.
    fn record_round_answer(self: &Rc<Self>, round: &Rc<PairRound>, task_id: &str, answer: &str) {
        let recording: Promise<Result<()>> = match round.tasks.get(task_id).map(|item| &item.kind) {
            Some(RoundItemKind::Pair(pair)) => {
                let Some(parsed) = parse_pair_check_answer(answer) else { return };
                let (checks, pair) = (self.pair_checks.clone(), pair.clone());
                rt::spawn(async move {
                    checks.record(&pair, parsed.verdict, Some(&parsed.note), PAIR_CHECK_INPUT_VERSION).await;
                    Ok(())
                })
            }
            Some(RoundItemKind::Source { source, payload }) => {
                let Some(accepted) = accepted_round_answer(&**source, payload, answer) else { return };
                let (source, payload) = (source.clone(), payload.clone());
                rt::spawn(async move { source.record(&payload, &accepted).await })
            }
            None => return,
        };
        let done = {
            let (this, round, task_id) = (self.clone(), round.clone(), task_id.to_owned());
            rt::spawn(async move {
                rt::promise::tick().await;
                let removed = async {
                    recording.await?;
                    round.recorded.borrow_mut().insert(task_id.clone());
                    remove_pair_check_task(&this.pair_inbox_dir, &task_id).await
                };
                if let Err(error) = removed.await {
                    this.warn("knowledge linking: a round answer could not be recorded", &error);
                }
                round.recordings.borrow_mut().shift_remove(&task_id);
            })
        };
        round.recordings.borrow_mut().insert(task_id.to_owned(), done);
    }
    /// Ends a pair-check round: no task is handed out any more; its chats finish their turn (or are interrupted), then the inbox is cleaned (answers recorded, the rest
    /// removed: written again while still worth checking).
    fn end_pair_round(self: &Rc<Self>, round: &Rc<PairRound>, interrupt: bool) {
        if round.ending.get() {
            if interrupt {
                round.pool.stop().detach();
            }
            return;
        }
        round.ending.set(true);
        round.broker.finish(KnowledgeWorkerDoneReason::RunFinished);
        let settled = if interrupt { round.pool.stop() } else { round.pool.settle(SETTLE_MS) };
        let ended = {
            let (this, round) = (self.clone(), round.clone());
            rt::spawn(async move {
                // Never inside this call, whoever ends the round.
                rt::promise::tick().await;
                settled.await;
                if let Err(error) = this.clean_pair_round(&round).await {
                    this.warn("knowledge linking: ending a pair-check round failed", &error);
                }
                if this.pair_round.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, &round)) {
                    this.pair_round.replace(None);
                }
                this.sync_turn();
                let at = this.now_iso();
                this.with_state(|state| end_workers(state, &at, |worker| worker.run_id == round.id));
                this.persist();
                this.emit_status();
                // A round that ran to its end with answers: the next one takes what is left (none left: it does not start). Bounded: an answered item is not asked again
                // before the next graph load, and one without an acceptable answer is given up on after a few rounds.
                if round.drained.get() && !round.recorded.borrow().is_empty() {
                    this.pair_round_due.set(true);
                }
                // Work that arrived during the round (it was due again): the next round, once linking is idle.
                if this.pair_round_due.get() && !this.stopped.get() {
                    this.pair_round_in_background();
                }
            })
        };
        round.ended.replace(ended);
    }
    /// The round's chats ended: its answers recorded, its inbox emptied, its items counted.
    async fn clean_pair_round(&self, round: &PairRound) -> Result<()> {
        round.broker.dispose();
        // Answers still being recorded finish first; the harvest then records only what they did not.
        loop {
            let recordings: Vec<Promise<()>> = round.recordings.borrow().values().cloned().collect();
            if recordings.is_empty() {
                break;
            }
            for recording in recordings {
                recording.await;
            }
        }
        self.pair_checks.flush().await;
        let recorded = round.recorded.borrow().clone();
        harvest_pair_check_inbox(&self.pair_inbox_dir, &*self.pair_checks, &self.round_sources(), &recorded).await?;
        self.count_round_attempts(round).await;
        Ok(())
    }
    /// After a round: an item chats gave up on (refused answers, or ended holding it) and nobody answered counts one failed attempt
    /// (`KnowledgePairChecks::failed_attempt`; given up on after `ROUND_TASK_MAX_ATTEMPTS`); an answered one is forgotten. An item never handed out, or one a usage limit or
    /// the round's end took from its chat, does not count.
    async fn count_round_attempts(&self, round: &PairRound) {
        for (task_id, item) in round.tasks.iter() {
            let recorded = round.recorded.borrow().contains(task_id);
            if recorded {
                self.round_answered.borrow_mut().insert(item.key.clone());
                self.pair_checks.answered(&item.key).await;
            } else if round.broker.give_ups_of(task_id) > 0 {
                self.pair_checks.failed_attempt(RoundAttemptItem { key: &item.key, step: item.step(), label: &item.label }).await;
            }
        }
    }
    fn on_pair_pool_event(self: &Rc<Self>, round: Option<&Rc<PairRound>>, event: WorkerPoolEvent) {
        if self.state.borrow().is_none() {
            return;
        }
        let end = |interrupt| {
            // Pair checks run only while an account can take them: the round ends, the pairs wait.
            if let Some(round) = round {
                self.end_pair_round(round, interrupt);
            }
        };
        match event {
            WorkerPoolEvent::Worker { record } => self.keep_worker(record),
            WorkerPoolEvent::Tokens { tokens, .. } => {
                let now = self.now();
                self.with_state(|state| add_tokens(state, now, tokens));
            }
            WorkerPoolEvent::Paused(_) => end(false),
            WorkerPoolEvent::Error { .. } => end(true),
            WorkerPoolEvent::Resumed => {}
        }
        self.persist();
        self.emit_status();
    }

    // Helpers

    fn probe(&self) -> Rc<dyn MykgProcessProbe> {
        self.opts.process_probe.clone().unwrap_or_else(|| Rc::new(ProcMykgProbe))
    }
    /// Stops the run's recorded child if a previous daemon left it running (`stop_stale_mykg`).
    async fn stop_stale(&self, record: &KnowledgeCurrentRunRecord) -> StaleMykgOutcome {
        let child = StaleMykgChild { pid: record.pid, start_time: record.pid_start_time, input_dir: Some(self.opts.store.mykg_input_dir().to_owned()) };
        stop_stale_mykg(&child, StopStaleMykgOptions { probe: Some(self.probe()), ..StopStaleMykgOptions::new(self.opts.clock.clone()) }).await
    }
    /// A run that could not start: the error is kept and the run is tried again after `ERROR_RETRY_MS`.
    fn pause_for_error(self: &Rc<Self>, message: String) {
        let at = self.now();
        self.with_state(|state| fail_until_retry(state, message, at));
        self.persist();
        self.schedule();
        self.emit_status();
    }
    fn now(&self) -> Date {
        self.opts.clock.now()
    }
    fn now_iso(&self) -> String {
        iso(self.now())
    }
    fn active(&self) -> Option<Rc<ActiveRun>> {
        self.active.borrow().clone()
    }
    fn is_active(&self, run: &Rc<ActiveRun>) -> bool {
        self.active.borrow().as_ref().is_some_and(|active| Rc::ptr_eq(active, run))
    }
    fn pair_round(&self) -> Option<Rc<PairRound>> {
        self.pair_round.borrow().clone()
    }
    fn is_newer(&self) -> bool {
        self.newer_notice.borrow().is_some()
    }
    fn clear_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.cancel();
        }
    }
    /// Reads or changes the state, if it is loaded; `f` calls nothing else.
    fn with_state<R>(&self, f: impl FnOnce(&mut KnowledgeLinkingStateRecord) -> R) -> Option<R> {
        self.state.borrow_mut().as_mut().map(f)
    }
    /// The recorded run, while it is `run_id`'s.
    fn with_run<R>(&self, run_id: &str, f: impl FnOnce(&mut KnowledgeCurrentRunRecord) -> R) -> Option<R> {
        self.with_state(|state| state.current_run.as_mut().filter(|record| record.id == run_id).map(f)).flatten()
    }
    /// The record of the run in flight, also once the state holds it no more.
    fn read_record<R>(&self, active: &ActiveRun, f: impl FnOnce(&KnowledgeCurrentRunRecord) -> R) -> Option<R> {
        if let Some(record) = self.state.borrow().as_ref().and_then(|state| state.current_run.as_ref()).filter(|record| record.id == active.run_id) {
            return Some(f(record));
        }
        active.ended_record.borrow().as_ref().map(f)
    }
    fn current_run(&self) -> Option<KnowledgeCurrentRunRecord> {
        self.state.borrow().as_ref()?.current_run.clone()
    }
    /// The recorded myKG session (`""`: none).
    fn session(&self) -> Option<String> {
        self.state.borrow().as_ref()?.session.clone().filter(|session| !session.is_empty())
    }
    /// The paths of the recorded session, when its name is one.
    fn session_paths(&self) -> Option<MykgSessionPaths> {
        self.session().filter(|session| is_mykg_session_name(session)).map(|session| mykg_session_paths(&self.mykg_dir, &session))
    }
    fn require_state(&self) -> Result<()> {
        if self.state.borrow().is_some() { Ok(()) } else { Err(not_started()) }
    }
    /// Writes the state as it is now, whether or not the promise is awaited.
    fn save(&self) -> Promise<Result<()>> {
        match &*self.state.borrow() {
            Some(state) => self.state_file.save(state),
            None => Promise::resolved(Ok(())),
        }
    }
    fn persist(&self) {
        let saved = self.save();
        let logger = self.opts.logger.clone();
        rt::spawn(async move {
            if let (Err(error), Some(logger)) = (saved.await, logger) {
                logger.warn("knowledge linking: state.json could not be written", json!({ "error": error.to_string() }));
            }
        })
        .detach();
    }
    fn emit_status(&self) {
        self.events.status.emit(&());
    }
    fn info(&self, message: &str, meta: Value) {
        if let Some(logger) = &self.opts.logger {
            logger.info(message, meta);
        }
    }
    fn warn(&self, message: &str, error: &Error) {
        self.warn_with(message, json!({ "error": error.to_string() }));
    }
    fn warn_with(&self, message: &str, meta: Value) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(message, meta);
        }
    }
}
impl KnowledgeLinkingPort for KnowledgeLinkingService {
    fn status(&self) -> KnowledgeLinkingState {
        // Before `start` has loaded the state, the changes it buffered (`early`) are what waits: they are replayed once it has, so a save made meanwhile is queued, never
        // "nothing to link".
        let pending_entries = match &*self.state.borrow() {
            Some(state) => state.pending_entry_ids.len(),
            None => self.early.borrow().iter().flat_map(|change| &change.entry_ids).collect::<IndexSet<_>>().len(),
        } as i64;
        let paused = |reason, message: &str, resumes_at| KnowledgeLinkingState::Paused { reason, message: message.to_owned(), resumes_at, pending_entries };
        if !self.opts.settings.enabled() {
            return paused(KnowledgePauseReason::PluginOff, "The Knowledge Graph plugin is off.", None);
        }
        if self.opts.runtime.current().is_none() {
            return paused(KnowledgePauseReason::NotInstalled, "myKG is not installed.", None);
        }
        if let Some(notice) = &*self.newer_notice.borrow() {
            return paused(KnowledgePauseReason::Error, &notice.message, None);
        }
        if let Some(active) = &*self.active.borrow() {
            if let Some(pause) = &*active.pool_pause.borrow() {
                return paused(pause.reason.into(), &pause.message, pause.resumes_at.clone());
            }
            return KnowledgeLinkingState::Running {
                run_id: active.run_id.clone(),
                mode: api_mode(active.mode),
                step: active.step.borrow().clone(),
                progress: active.progress.get(),
                pending_entries,
            };
        }
        if self.state.borrow().is_none() && pending_entries > 0 {
            return KnowledgeLinkingState::Queued { pending_entries, starts_at: self.now_iso(), behind: None };
        }
        if let Some(pause) = self.state.borrow().as_ref().and_then(|state| state.pause.as_ref()) {
            return paused(api_pause_reason(pause.reason), &pause.message, pause.resumes_at.clone());
        }
        let waits = |state: &KnowledgeLinkingStateRecord| pending_entries > 0 || state.rebuild_requested || state.current_run.is_some();
        let queued = self.state.borrow().as_ref().is_some_and(waits);
        if queued {
            // Another graph links now (one graph does LLM work at a time): this one starts when it is done. (It asks the other graph's name: nothing is borrowed.)
            let behind = self.opts.turn.as_ref().and_then(|shared| shared.turn.run_waits_behind(&self.turn_member));
            let starts_at = self.starts_at.get().map_or_else(|| self.now_iso(), date::iso);
            return KnowledgeLinkingState::Queued { pending_entries, starts_at, behind };
        }
        KnowledgeLinkingState::Idle
    }
    fn entries_changed(&self, change: &KnowledgeEntryChange) {
        if let Some(this) = self.this.upgrade() {
            this.changed(change);
        }
    }
}

fn not_started() -> Error {
    Error::new("The knowledge linking service is not started.")
}

/// TS's falsy "": nothing.
fn non_empty(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

fn iso(date: Date) -> String {
    date.to_iso_string().unwrap_or_default()
}

fn ms(date: Date) -> i64 {
    date.get_time() as i64
}

fn div_ceil(value: i64, by: i64) -> i64 {
    (value + by - 1) / by
}

fn mint_id(prefix: &str) -> String {
    format!("{prefix}{}", crypto::random_hex(6))
}

/// The run works on the recorded session (else it extracts everything).
fn updates(mode: KnowledgeRunRecordMode) -> bool {
    matches!(mode, KnowledgeRunRecordMode::Update | KnowledgeRunRecordMode::GrowSchema)
}

fn api_mode(mode: KnowledgeRunRecordMode) -> KnowledgeRunMode {
    match mode {
        KnowledgeRunRecordMode::Full => KnowledgeRunMode::Full,
        KnowledgeRunRecordMode::Update => KnowledgeRunMode::Update,
        KnowledgeRunRecordMode::GrowSchema => KnowledgeRunMode::GrowSchema,
        KnowledgeRunRecordMode::Rebuild => KnowledgeRunMode::Rebuild,
    }
}

fn api_pause_reason(reason: KnowledgePauseRecordReason) -> KnowledgePauseReason {
    match reason {
        KnowledgePauseRecordReason::UsageLimit => KnowledgePauseReason::UsageLimit,
        KnowledgePauseRecordReason::NoAccount => KnowledgePauseReason::NoAccount,
        KnowledgePauseRecordReason::NotInstalled => KnowledgePauseReason::NotInstalled,
        KnowledgePauseRecordReason::PluginOff => KnowledgePauseReason::PluginOff,
        KnowledgePauseRecordReason::Error => KnowledgePauseReason::Error,
    }
}

/// `ids` join the pending set: ahead of what waits already (`first`), or after it.
fn add_pending(state: &mut KnowledgeLinkingStateRecord, ids: impl IntoIterator<Item = String>, first: bool) {
    let waiting = std::mem::take(&mut state.pending_entry_ids);
    let pending: IndexSet<String> = if first { ids.into_iter().chain(waiting).collect() } else { waiting.into_iter().chain(ids).collect() };
    state.pending_entry_ids = pending.into_iter().collect();
}

/// The run leaves these entries (if any) to the next one.
fn wait_for_next_run(state: &mut KnowledgeLinkingStateRecord, ids: Vec<String>, now: &str) {
    if !ids.is_empty() {
        add_pending(state, ids, false);
        state.pending_since.get_or_insert_with(|| now.to_owned());
    }
}

/// The error is kept, and linking paused until its retry.
fn fail_until_retry(state: &mut KnowledgeLinkingStateRecord, message: String, at: Date) {
    state.last_error = Some(KnowledgeLastErrorRecord { message: message.clone(), at: iso(at), extra: Map::new() });
    let resumes_at = Some(date::iso(ms(at) + ERROR_RETRY_MS));
    state.pause = Some(KnowledgePauseRecord { reason: KnowledgePauseRecordReason::Error, message, resumes_at, extra: Map::new() });
}

/// The records of these chats that still say they run are done.
fn end_workers(state: &mut KnowledgeLinkingStateRecord, at: &str, ended: impl Fn(&KnowledgeWorkerRecord) -> bool) {
    for worker in state.workers.iter_mut().filter(|worker| worker.state == KnowledgeWorkerRecordState::Running) {
        if ended(worker) {
            worker.state = KnowledgeWorkerRecordState::Done;
            worker.finished_at = Some(at.to_owned());
        }
    }
}

fn running_summary(record: &KnowledgeCurrentRunRecord) -> KnowledgeRunSummary {
    KnowledgeRunSummary {
        id: record.id.clone(),
        mode: api_mode(record.mode),
        started_at: record.started_at.clone(),
        finished_at: None,
        duration_ms: None,
        entries: record.entry_ids.len() as i64,
        tasks: record.tasks,
        tokens_in: record.tokens_in,
        tokens_out: record.tokens_out,
        outcome: KnowledgeRunOutcome::Running,
        error: None,
    }
}

fn to_run_summary(record: &KnowledgeRunRecord) -> KnowledgeRunSummary {
    KnowledgeRunSummary {
        id: record.id.clone(),
        mode: api_mode(record.mode),
        started_at: record.started_at.clone(),
        finished_at: record.finished_at.clone(),
        duration_ms: record.duration_ms.map(|duration| duration as i64),
        entries: record.entries,
        tasks: record.tasks,
        tokens_in: record.tokens_in,
        tokens_out: record.tokens_out,
        outcome: match record.outcome {
            KnowledgeRunRecordOutcome::Running => KnowledgeRunOutcome::Running,
            KnowledgeRunRecordOutcome::Ok => KnowledgeRunOutcome::Ok,
            KnowledgeRunRecordOutcome::Failed => KnowledgeRunOutcome::Failed,
            KnowledgeRunRecordOutcome::Cancelled => KnowledgeRunOutcome::Cancelled,
        },
        error: record.error.clone(),
    }
}

fn to_worker_view(record: &KnowledgeWorkerRecord) -> KnowledgeWorkerView {
    KnowledgeWorkerView {
        session_id: record.session_id.clone(),
        account_id: record.account_id.clone(),
        run_id: record.run_id.clone(),
        state: match record.state {
            KnowledgeWorkerRecordState::Running => KnowledgeWorkerState::Running,
            KnowledgeWorkerRecordState::Done => KnowledgeWorkerState::Done,
            KnowledgeWorkerRecordState::Failed => KnowledgeWorkerState::Failed,
        },
        tasks: record.tasks,
        started_at: record.started_at.clone(),
        finished_at: record.finished_at.clone(),
    }
}

fn day_key(ms: i64) -> String {
    date::iso(ms).chars().take(10).collect()
}

fn add_tokens(state: &mut KnowledgeLinkingStateRecord, now: Date, used: KnowledgeTokenCount) {
    let plus = |count: &KnowledgeTokenPairRecord| KnowledgeTokenPairRecord { in_: count.in_ + used.r#in, out: count.out + used.out, extra: Map::new() };
    let tokens = &mut state.tokens;
    tokens.total = plus(&tokens.total);
    let key = day_key(ms(now));
    let day = plus(&tokens.by_day.get(&key).cloned().unwrap_or_default());
    tokens.by_day.insert(key, day);
    let mut keys: Vec<String> = tokens.by_day.keys().cloned().collect();
    sort::sort(&mut keys);
    for old in &keys[..keys.len().saturating_sub(KNOWLEDGE_TOKEN_DAYS_MAX)] {
        tokens.by_day.shift_remove(old);
    }
}

/// The last 7 UTC days, today included.
fn week_tokens(state: &KnowledgeLinkingStateRecord, now: Date) -> KnowledgeTokenCount {
    let mut week = KnowledgeTokenCount::default();
    for day in (0..7).filter_map(|i| state.tokens.by_day.get(&day_key(ms(now) - i * 86_400_000))) {
        week.r#in += day.in_;
        week.out += day.out;
    }
    week
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
