//! Port of apps/daemon/src/workflows/run-store.ts
//!
//! Runs on disk (spec §5.8):
//!
//! ```text
//! <runsDir>/<runId>/run.json                    the whole run (atomic rewrite, serialized per run)
//! <runsDir>/<runId>/events.ndjson               the run's progress, appended
//! <runsDir>/<runId>/nodes/<nodeId>/<attempt>/   an attempt's files (sandbox logs, output.json, …)
//! <runsDir>/index.json                          a CACHE of the per-workflow summaries
//! ```
//!
//! The run directories are the authority. [`FileRunStore::init`] walks them and builds the in-memory index (summaries per workflow, newest
//! first); `index.json` only saves re-reading an unchanged run.json (an entry is reused when the file's size and mtime still match), and is
//! rewritten, coalesced, after changes. An unreadable run.json is skipped with a warning.
//!
//! Writes of one run are serialized and coalesced: a `save` queued while a write of the same run is in flight replaces the content that write
//! will carry, so the file always ends at the latest state and never goes back. A run deleted (a workflow delete, the retention sweep) is
//! remembered, so a late `save` or `append_event` never recreates its directory.
use super::summary::RunSummaries;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{ListWorkflowRunsResponse, WorkflowRun, WorkflowRunSummary};
use orq_workflows_1::workflows::contracts::{ListRunsOptions, PersistedRun, RunStore};
use rt::console::{Logger, console};
use rt::json::{Map, Value};
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// What [`FileRunStore::new`] takes.
#[derive(Clone)]
pub struct RunStoreOptions {
    /// `workflow_runs_dir(base_dir)`.
    pub dir: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// A persisted run as the wire serves it (`GET /api/workflow-runs/:runId` without the engine): the store's own bookkeeping (`version`,
/// `depth`, `seeded_outputs`, `from_node_id`, the frozen `sub_workflows` (as their revisions only), each block's `waiting_on` and
/// `output_file`) is dropped and every block output is cut to the inline preview.
pub fn persisted_run_to_wire(run: &PersistedRun) -> WorkflowRun {
    todo!("{}", run.id)
}

struct IndexEntry {
    summary: WorkflowRunSummary,
    /// run.json's size and mtime when the summary was taken (the cache key); -1 while a write is in flight.
    size: i64,
    mtime_ms: f64,
}

struct RunWriter {
    writing: Promise<Result<()>>,
    queued: Option<Promise<Result<()>>>,
    content: String,
}

/// What the spawned writes share with the store.
struct Inner {
    dir: String,
    logger: Rc<dyn Logger>,
    /// runId → entry.
    entries: RefCell<IndexMap<String, IndexEntry>>,
    /// workflowId → its runs' ids, newest first.
    by_workflow: RefCell<IndexMap<String, Vec<String>>>,
    writers: RefCell<IndexMap<String, Rc<RefCell<RunWriter>>>>,
    event_writes: RefCell<IndexMap<String, Promise<Result<()>>>>,
    deleted: RefCell<IndexSet<String>>,
    index_writing: RefCell<Promise<()>>,
    index_queued: RefCell<Option<Promise<()>>>,
}

/// The runs on disk. Shared as `Rc<FileRunStore>`, which coerces to `Rc<dyn RunStore>` and `Rc<dyn RunSummaries>`. On the concrete type
/// [`save`](FileRunStore::save) and [`append_event`](FileRunStore::append_event) start at the call, as in TS; through [`RunStore`] they are
/// lazy.
pub struct FileRunStore(Rc<Inner>);

impl FileRunStore {
    /// An empty index; [`FileRunStore::init`] reads the directories.
    pub fn new(options: RunStoreOptions) -> Rc<Self> {
        Rc::new(Self(Rc::new(Inner {
            dir: rt::path::resolve(&[&options.dir]),
            logger: options.logger.unwrap_or_else(console),
            entries: RefCell::default(),
            by_workflow: RefCell::default(),
            writers: RefCell::default(),
            event_writes: RefCell::default(),
            deleted: RefCell::default(),
            index_writing: RefCell::new(Promise::resolved(())),
            index_queued: RefCell::default(),
        })))
    }

    /// Build the index from the run directories (index.json only short-cuts unchanged run.json files). Call once at boot, before anything
    /// reads the store. Never fatal: a directory that cannot be read is an empty history, logged.
    pub async fn init(&self) {
        todo!()
    }

    /// Records a new run. Fails on an id that is not 1-128 letters, digits, `_` or `-`.
    pub async fn create(&self, run: &PersistedRun) -> Result<()> {
        todo!("{}", run.id)
    }

    /// Atomic rewrite of run.json; the index follows at once, before this returns. Resolves when a write holding this state (or a later one)
    /// landed. Nothing for an invalid id or a deleted run.
    pub fn save(&self, run: &PersistedRun) -> Promise<Result<()>> {
        todo!("{}", run.id)
    }

    /// The run as recorded, after any write in flight; `None` when there is none, or it is unreadable.
    pub async fn load(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        todo!("{run_id}")
    }

    /// Whether a run with this id is recorded (readable or not); fails when that cannot be told.
    pub async fn exists(&self, run_id: &str) -> Result<bool> {
        todo!("{run_id}")
    }

    /// The summary of a run the index knows (no I/O).
    pub fn summary_of(&self, run_id: &str) -> Option<WorkflowRunSummary> {
        self.0.entries.borrow().get(run_id).map(|entry| entry.summary.clone())
    }

    /// Runs whose status is queued/running.
    pub async fn list_unfinished(&self) -> Result<Vec<PersistedRun>> {
        todo!()
    }

    /// A page of a workflow's runs, newest first. An unknown cursor (a run swept meanwhile, a foreign id) reads as a first page.
    pub async fn list_for_workflow(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        todo!("{workflow_id} {opts:?}")
    }

    /// The workflow's newest run.
    pub fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary> {
        todo!("{workflow_id}")
    }

    /// The workflow's queued and running runs, newest first.
    pub fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary> {
        todo!("{workflow_id}")
    }

    /// Appends to events.ndjson, in call order. Nothing for an invalid id or a deleted run.
    pub fn append_event(&self, run_id: &str, event: Map<String, Value>) -> Promise<Result<()>> {
        todo!("{run_id} {event:?}")
    }

    /// `<runsDir>/<runId>/nodes/<nodeId>/<attempt>`: the path only, nothing created. Fails on an invalid run id.
    pub fn attempt_path(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        todo!("{run_id} {node_id} {attempt}")
    }

    /// The same, created (0700).
    pub async fn attempt_dir(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        todo!("{run_id} {node_id} {attempt}")
    }

    /// Writes a big output beside the attempt (`output.json`, 0600) and returns its path.
    pub async fn write_output_file(&self, run_id: &str, node_id: &str, attempt: i64, output: &Value) -> Result<String> {
        todo!("{run_id} {node_id} {attempt} {output}")
    }

    /// Reads one back; fails on a path outside the runs directory.
    pub async fn read_output_file(&self, path: &str) -> Result<Value> {
        todo!("{path}")
    }

    /// Removes the workflow's runs, but those in `keep`.
    pub async fn delete_for_workflow(&self, workflow_id: &str, keep: Option<&IndexSet<String>>) -> Result<()> {
        todo!("{workflow_id} {keep:?}")
    }

    /// Every workflow id with a run on record (a deleted workflow's kept runs included).
    pub fn workflow_ids(&self) -> Vec<String> {
        self.0.by_workflow.borrow().keys().cloned().collect()
    }

    /// Retention: the newest `runs_per_workflow` and nothing older than `run_retention_days`; never an active run, nor one whose temporary
    /// project is still there (its record is the only thing that names the project).
    pub async fn sweep(&self) -> Result<()> {
        todo!()
    }

    /// Waits for every write started or queued so far. Never fails.
    pub async fn flush(&self) {
        todo!()
    }
}

#[async_trait(?Send)]
impl RunStore for FileRunStore {
    async fn create(&self, run: &PersistedRun) -> Result<()> {
        FileRunStore::create(self, run).await
    }
    async fn save(&self, run: &PersistedRun) -> Result<()> {
        FileRunStore::save(self, run).await
    }
    async fn load(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        FileRunStore::load(self, run_id).await
    }
    async fn exists(&self, run_id: &str) -> Result<bool> {
        FileRunStore::exists(self, run_id).await
    }
    async fn list_unfinished(&self) -> Result<Vec<PersistedRun>> {
        FileRunStore::list_unfinished(self).await
    }
    async fn list_for_workflow(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        FileRunStore::list_for_workflow(self, workflow_id, opts).await
    }
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary> {
        FileRunStore::latest_for_workflow(self, workflow_id)
    }
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary> {
        FileRunStore::active_for_workflow(self, workflow_id)
    }
    async fn append_event(&self, run_id: &str, event: Map<String, Value>) -> Result<()> {
        FileRunStore::append_event(self, run_id, event).await
    }
    async fn attempt_dir(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        FileRunStore::attempt_dir(self, run_id, node_id, attempt).await
    }
    async fn write_output_file(&self, run_id: &str, node_id: &str, attempt: i64, output: &Value) -> Result<String> {
        FileRunStore::write_output_file(self, run_id, node_id, attempt, output).await
    }
    async fn read_output_file(&self, path: &str) -> Result<Value> {
        FileRunStore::read_output_file(self, path).await
    }
    async fn delete_for_workflow(&self, workflow_id: &str, keep: Option<&IndexSet<String>>) -> Result<()> {
        FileRunStore::delete_for_workflow(self, workflow_id, keep).await
    }
    fn workflow_ids(&self) -> Vec<String> {
        FileRunStore::workflow_ids(self)
    }
    async fn sweep(&self) -> Result<()> {
        FileRunStore::sweep(self).await
    }
}
impl RunSummaries for FileRunStore {
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary> {
        FileRunStore::latest_for_workflow(self, workflow_id)
    }
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary> {
        FileRunStore::active_for_workflow(self, workflow_id)
    }
}
