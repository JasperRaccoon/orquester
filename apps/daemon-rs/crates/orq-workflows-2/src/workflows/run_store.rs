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
use super::run_context::{cut_store_keys_of_blocks, json_bytes, public_block, sub_workflow_revisions_of, to_run_summary};
use super::summary::RunSummaries;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{ListWorkflowRunsResponse, WORKFLOW_LIMITS, WorkflowBlockRun, WorkflowRun, WorkflowRunSummary, is_run_active};
use orq_root_1::agent_hooks::write_file_atomic;
use orq_workflows_1::workflows::contracts::{ListRunsOptions, PersistedRun, RunStore};
use rt::console::{Logger, console};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::{Error, Promise, Result, crypto, date, path, re, sort, str16};
use serde::{Deserialize, Serialize, Serializer};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::LazyLock;

/// What [`FileRunStore::new`] takes.
#[derive(Clone)]
pub struct RunStoreOptions {
    /// `workflow_runs_dir(base_dir)`.
    pub dir: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// Newest first: `queued_at` descending, then id descending (deterministic).
fn newest_first(a: &WorkflowRunSummary, b: &WorkflowRunSummary) -> Ordering {
    str16::compare(&b.queued_at, &a.queued_at).then_with(|| str16::compare(&b.id, &a.id))
}

/// Cuts a block's (or a pass's) output to the inline preview: whole when it fits, else the head of its JSON text.
fn preview(output: &mut Option<Value>, output_truncated: &mut Option<bool>, has_file: bool) {
    let max_bytes = WORKFLOW_LIMITS.inline_output_preview_bytes;
    let mut truncated = has_file;
    if let Some(value) = output.as_mut().filter(|value| json_bytes(Some(value)) > max_bytes) {
        let text = json::stringify_pretty(value, 2);
        *value = text[..text.floor_char_boundary(max_bytes)].trim_end_matches('\u{FFFD}').into();
        truncated = true;
    }
    if truncated {
        *output_truncated = Some(true);
    }
}

/// `run.json`: the run with its keys in the order the engine gives it them, a summary's fields apart from each other.
struct RunFile<'a>(&'a PersistedRun);
impl Serialize for RunFile<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        static KEYS: LazyLock<rt::Origin> = LazyLock::new(|| {
            #[rustfmt::skip]
            let keys = [
                "version", "id", "workflowId", "workflowName", "status", "trigger", "test", "queuedAt", "definition", "triggerPayload",
                "blocks", "takenEdges", "deadEdges", "depth", "parentRunId", "retryOf", "fromNodeId", "testNodeOnly", "usePinned", "startedBy",
                "queuedFor", "subWorkflows", "parentAttempt", "startedAt", "tempProject", "projectPath", "current", "gates", "gateNotices",
                "parkedMs", "parkedSince", "loopCounters", "loopLimits", "finalOutputNodeId",
                "finalOutput", "endedAt", "durationMs", "skipReason", "error", "errorKind",
            ];
            rt::Origin::ordered(&keys)
        });
        KEYS.write(self.0, serializer)
    }
}

/// A persisted run as the wire serves it (`GET /api/workflow-runs/:runId` without the engine): the store's own bookkeeping (`version`,
/// `depth`, `seeded_outputs`, `from_node_id`, the frozen `sub_workflows` (as their revisions only), each block's `waiting_on` and
/// `output_file`) is dropped and every block output is cut to the inline preview.
pub fn persisted_run_to_wire(run: &PersistedRun) -> WorkflowRun {
    let mut summary = run.summary.clone();
    // The engine's own fields TS leaves on the wire, though no type names them.
    let mut keep = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            summary.extra.insert(key.into(), value);
        }
    };
    keep("testNodeOnly", run.test_node_only.map(Into::into));
    keep("queuedFor", run.queued_for.map(|queued_for| queued_for.as_str().into()));
    keep("finalOutputNodeId", run.final_output_node_id.clone().map(Into::into));
    keep("usePinned", run.use_pinned.map(Into::into));
    let read_blocks = run.as_read.as_ref().map_or(&Value::Null, |read| &read.raw()["blocks"]);
    let mut blocks = IndexMap::new();
    for (node_id, block) in &run.blocks {
        let read = &read_blocks[node_id];
        // Loops: earlier passes cross without their file paths and interruption markers, and the pass bookkeeping
        // (`pass_attempt_base`, `loop_edge_id`) stays in the store.
        let passes = block.passes.as_ref().map(|passes| {
            let cut = passes.iter().enumerate().map(|(index, persisted)| {
                let mut pass = persisted.pass.clone();
                preview(&mut pass.output, &mut pass.output_truncated, persisted.output_file.is_some() || read["passes"][index].get("outputFile").is_some());
                pass
            });
            cut.collect()
        });
        let mut wire = WorkflowBlockRun { passes, ..public_block(block) };
        preview(&mut wire.output, &mut wire.output_truncated, block.output_file.is_some() || read.get("outputFile").is_some());
        blocks.insert(node_id.clone(), wire);
    }
    WorkflowRun {
        summary,
        definition: (*run.definition).clone(),
        sub_workflow_revisions: sub_workflow_revisions_of(run).or_else(|| run.sub_workflow_revisions.clone()),
        trigger_payload: run.trigger_payload.clone(),
        blocks,
        taken_edges: run.taken_edges.clone(),
        dead_edges: run.dead_edges.clone(),
        final_output: run.final_output.clone(),
        started_by: run.started_by.clone(),
        gates: run.gates.clone(),
        loop_counters: run.loop_counters.clone(),
        loop_limits: run.loop_limits.clone(),
        parked_ms: run.parked_ms,
        parked_since: run.parked_since.clone(),
        as_read: run.as_read.as_ref().map(|read| Rc::new(read.cut(cut_store_keys))),
    }
}

/// Takes out of a run's JSON what the store keeps to itself.
fn cut_store_keys(run: &mut Value) {
    cut_store_keys_of_blocks(run);
    let Value::Object(run) = run else { return };
    for key in ["version", "depth", "seededOutputs", "fromNodeId", "subWorkflows", "parentAttempt", "gateNotices"] {
        run.shift_remove(key);
    }
}

fn is_run_id(id: &str) -> bool {
    re!(r"^[A-Za-z0-9_-]{1,128}$").test(id)
}

/// A path segment for an id: the id itself when it is plainly safe, else a stable hash of it.
fn path_segment(id: &str) -> String {
    if is_run_id(id) { id.to_owned() } else { format!("x-{:.40}", crypto::sha256_hex(id)) }
}

fn code_of(error: &Error) -> String {
    error.code().map_or_else(|| error.to_string(), str::to_owned)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    #[serde(with = "shared")]
    summary: Rc<WorkflowRunSummary>,
    /// run.json's size and mtime when the summary was taken (the cache key); -1 while a write is in flight.
    #[serde(with = "rt::serde_ext::int")]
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
    /// workflowId → its runs' summaries, newest first.
    by_workflow: RefCell<IndexMap<String, Vec<Rc<WorkflowRunSummary>>>>,
    writers: RefCell<IndexMap<String, Rc<RefCell<RunWriter>>>>,
    event_writes: RefCell<IndexMap<String, Promise<Result<()>>>>,
    deleted: RefCell<IndexSet<String>>,
    index_writing: RefCell<Promise<()>>,
    index_queued: RefCell<Option<Promise<()>>>,
}

impl Inner {
    fn run_file(&self, run_id: &str) -> String {
        path::join(&[&self.dir, run_id, "run.json"])
    }

    fn is_deleted(&self, run_id: &str) -> bool {
        self.deleted.borrow().contains(run_id)
    }

    /// Puts a run's newest summary into the index (keeps the newest-first order).
    fn index(&self, summary: WorkflowRunSummary) {
        let summary = Rc::new(summary);
        let mut by_workflow = self.by_workflow.borrow_mut();
        // A new stamp of -1: the file's belongs to the OLD summary. Until the write lands and re-stamps it, the cached index must not pair
        // the new file with a stale summary (a crash in between would leave an unfinished run listed as finished, never resumed).
        let entry = IndexEntry { summary: summary.clone(), size: -1, mtime_ms: -1.0 };
        let previous = self.entries.borrow_mut().insert(summary.id.clone(), entry);
        if let Some(list) = previous.and_then(|previous| by_workflow.get_mut(&previous.summary.workflow_id)) {
            list.retain(|other| other.id != summary.id);
        }
        let list = by_workflow.entry(summary.workflow_id.clone()).or_default();
        let at = list.iter().position(|other| newest_first(&summary, other).is_lt()).unwrap_or(list.len());
        list.insert(at, summary);
    }

    async fn write_run(self: Rc<Self>, run_id: String, writer: Rc<RefCell<RunWriter>>) -> Result<()> {
        let content = {
            let mut writer = writer.borrow_mut();
            writer.queued = None;
            writer.content.clone()
        };
        if self.is_deleted(&run_id) {
            return Ok(());
        }
        let file = self.run_file(&run_id);
        write_file_atomic(&file, &content, 0o600, false, Default::default()).await?;
        // Without a stamp, the next load re-reads the file.
        if let Ok(info) = fs::stat(&file).await
            && let Some(entry) = self.entries.borrow_mut().get_mut(&run_id)
        {
            entry.size = info.size;
            entry.mtime_ms = info.mtime_ms();
        }
        self.persist_index().detach();
        Ok(())
    }

    async fn delete_run(self: Rc<Self>, run_id: String) {
        self.deleted.borrow_mut().insert(run_id.clone());
        let entry = self.entries.borrow_mut().shift_remove(&run_id);
        if let Some(entry) = entry {
            let mut by_workflow = self.by_workflow.borrow_mut();
            if let Some(list) = by_workflow.get_mut(&entry.summary.workflow_id) {
                list.retain(|other| other.id != run_id);
                if list.is_empty() {
                    by_workflow.shift_remove(&entry.summary.workflow_id);
                }
            }
        }
        self.written(&run_id).await;
        let events = self.event_writes.borrow().get(&run_id).cloned();
        if let Some(events) = events {
            let _ = events.await;
        }
        self.writers.borrow_mut().shift_remove(&run_id);
        self.event_writes.borrow_mut().shift_remove(&run_id);
        // Retries: a detached sandbox runner of a run being cancelled can still write its exit.json into an attempt directory while the
        // tree is removed (ENOTEMPTY); a later write finds no directory.
        let options = RmOptions { max_retries: 5, retry_delay: 50, ..RmOptions::RECURSIVE_FORCE };
        if let Err(error) = fs::rm(&path::join(&[&self.dir, &run_id]), options).await {
            self.logger.warn(&format!("workflow run {run_id} could not be deleted ({})", code_of(&error)));
        }
    }

    /// Waits for the run's latest write, failed or not.
    async fn written(&self, run_id: &str) {
        let writing = self.writers.borrow().get(run_id).map(|writer| writer.borrow().writing.clone());
        if let Some(writing) = writing {
            let _ = writing.await;
        }
    }

    /// run.json as it stands, when it is a run's: TS's own test, which looks no deeper.
    async fn read_run_json(&self, run_id: &str) -> Option<Value> {
        let run = json::parse(&fs::read_file_to_string(&self.run_file(run_id)).await.ok()?).ok()?;
        let named = run.get("version").and_then(Value::as_f64) == Some(1.0) && run.get("id").and_then(Value::as_str) == Some(run_id);
        let texts = ["workflowId", "status", "queuedAt"].iter().all(|key| run.get(key).is_some_and(Value::is_string));
        let blocks = run.get("blocks").is_some_and(|blocks| blocks.is_object() || blocks.is_array());
        (named && texts && blocks).then_some(run)
    }

    async fn read_run_file(&self, run_id: &str) -> Option<PersistedRun> {
        json::from_value(self.read_run_json(run_id).await?).ok()
    }

    fn index_file(&self) -> String {
        path::join(&[&self.dir, "index.json"])
    }

    /// Missing or unreadable is empty: it is a cache, every run.json is read instead.
    async fn read_index_cache(&self) -> IndexMap<String, IndexEntry> {
        let text = fs::read_file_to_string(&self.index_file()).await.unwrap_or_default();
        let mut raw = json::parse(&text).unwrap_or_default();
        if raw.get("version").and_then(Value::as_f64) != Some(1.0) {
            return IndexMap::new();
        }
        let Some(Value::Object(runs)) = raw.get_mut("runs").map(Value::take) else { return IndexMap::new() };
        let usable = |entry: &Value| {
            let summary = entry.get("summary");
            let text = |key: &str| summary.and_then(|summary| summary.get(key)).is_some_and(Value::is_string);
            text("workflowId") && text("queuedAt") && text("status")
        };
        let entries = runs.into_iter().filter(|(_, entry)| usable(entry));
        entries.filter_map(|(run_id, entry)| Some((run_id, json::from_value(entry).ok()?))).collect()
    }

    /// Coalesced: every change made while a write runs rides the ONE write queued after it.
    fn persist_index(self: &Rc<Self>) -> Promise<()> {
        if let Some(queued) = &*self.index_queued.borrow() {
            return queued.clone();
        }
        let (inner, writing) = (self.clone(), self.index_writing.borrow().clone());
        let next = rt::spawn(async move {
            writing.await;
            rt::promise::tick().await;
            *inner.index_queued.borrow_mut() = None;
            let content = {
                let entries = inner.entries.borrow();
                // An entry whose file stamp is unknown yet (a write in flight) is not cached.
                let runs: IndexMap<&String, &IndexEntry> = entries.iter().filter(|(_, entry)| entry.size >= 0).collect();
                #[derive(Serialize)]
                struct IndexFile<'a> {
                    version: i64,
                    runs: IndexMap<&'a String, &'a IndexEntry>,
                }
                json::stringify(&IndexFile { version: 1, runs })
            };
            if let Err(error) = write_file_atomic(&inner.index_file(), &content, 0o600, false, Default::default()).await {
                inner.logger.warn(&format!("workflow-runs/index.json could not be written ({})", code_of(&error)));
            }
        });
        *self.index_queued.borrow_mut() = Some(next.clone());
        *self.index_writing.borrow_mut() = next.clone();
        next
    }
}

/// `Rc<WorkflowRunSummary>` as the summary itself.
mod shared {
    use super::{Deserialize, Rc, Serialize, WorkflowRunSummary};
    pub fn serialize<S: serde::Serializer>(summary: &Rc<WorkflowRunSummary>, to: S) -> Result<S::Ok, S::Error> {
        (**summary).serialize(to)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Rc<WorkflowRunSummary>, D::Error> {
        WorkflowRunSummary::deserialize(from).map(Rc::new)
    }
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
        let inner = &self.0;
        inner.entries.borrow_mut().clear();
        inner.by_workflow.borrow_mut().clear();
        let refused = |what: &str, error: &Error| {
            inner.logger.error(&format!("workflow-runs could not be {what} ({}); no run history this run.", code_of(error)));
        };
        if let Err(error) = fs::mkdir(&inner.dir, MkdirOptions::RECURSIVE).await {
            return refused("created", &error);
        }
        let mut cached = inner.read_index_cache().await;
        let names = match fs::readdir_types(&inner.dir).await {
            Ok(names) => names,
            Err(error) => return refused("listed", &error),
        };
        for run_id in names.into_iter().filter(|entry| entry.is_directory()).map(|entry| entry.name).filter(|name| is_run_id(name)) {
            // A directory without run.json (its create never finished) is not a run.
            let Ok(info) = fs::stat(&inner.run_file(&run_id)).await else { continue };
            let (size, mtime_ms) = (info.size, info.mtime_ms());
            let hit = cached.swap_remove(&run_id).filter(|hit| hit.size == size && hit.mtime_ms == mtime_ms && hit.summary.id == run_id);
            let entry = match hit {
                Some(hit) => hit,
                None => match inner.read_run_file(&run_id).await {
                    Some(run) => IndexEntry { summary: Rc::new(to_run_summary(&run)), size, mtime_ms },
                    None => {
                        inner.logger.warn(&format!("workflow-runs/{run_id}/run.json is unreadable; the run is not listed."));
                        continue;
                    }
                },
            };
            inner.entries.borrow_mut().insert(run_id, entry);
        }
        {
            let mut by_workflow = inner.by_workflow.borrow_mut();
            for entry in inner.entries.borrow().values() {
                by_workflow.entry(entry.summary.workflow_id.clone()).or_default().push(entry.summary.clone());
            }
            for list in by_workflow.values_mut() {
                sort::sort_by(list, |a, b| newest_first(a, b));
            }
        }
        inner.persist_index().await;
    }

    /// Records a new run. Fails on an id that is not 1-128 letters, digits, `_` or `-`.
    pub async fn create(&self, run: &PersistedRun) -> Result<()> {
        if !is_run_id(&run.id) {
            return Err(Error::new("A run id must be 1-128 letters, digits, _ or -"));
        }
        self.0.deleted.borrow_mut().shift_remove(&run.id);
        fs::mkdir(&path::join(&[&self.0.dir, &run.id]), MkdirOptions::RECURSIVE).await?;
        self.save(run).await
    }

    /// Atomic rewrite of run.json; the index follows at once, before this returns. Resolves when a write holding this state (or a later one)
    /// landed. Nothing for an invalid id or a deleted run.
    pub fn save(&self, run: &PersistedRun) -> Promise<Result<()>> {
        let (inner, run_id) = (&self.0, run.id.clone());
        if !is_run_id(&run_id) || inner.is_deleted(&run_id) {
            return Promise::resolved(Ok(()));
        }
        let content = format!("{}\n", json::stringify(&RunFile(run)));
        inner.index(to_run_summary(run));
        let new = || Rc::new(RefCell::new(RunWriter { writing: Promise::resolved(Ok(())), queued: None, content: String::new() }));
        let writer = inner.writers.borrow_mut().entry(run_id.clone()).or_insert_with(new).clone();
        writer.borrow_mut().content = content;
        if let Some(queued) = &writer.borrow().queued {
            return queued.clone();
        }
        let writing = writer.borrow().writing.clone();
        let write = inner.clone().write_run(run_id.clone(), writer.clone());
        let next = rt::spawn(async move {
            let _ = writing.await;
            // Never within `save`: every state of the same turn rides this write.
            rt::promise::tick().await;
            write.await
        });
        writer.borrow_mut().queued = Some(next.clone());
        writer.borrow_mut().writing = next.clone();
        let (inner, written) = (inner.clone(), next.clone());
        rt::spawn(async move {
            if let Err(error) = written.clone().await {
                inner.logger.error(&format!("workflow run {run_id} could not be saved ({})", code_of(&error)));
                return;
            }
            let mut writers = inner.writers.borrow_mut();
            let idle = writers.get(&run_id).is_some_and(|current| {
                let current_writer = current.borrow();
                Rc::ptr_eq(current, &writer) && current_writer.queued.is_none() && current_writer.writing.ptr_eq(&written)
            });
            if idle {
                writers.shift_remove(&run_id);
            }
        })
        .detach();
        next
    }

    /// The run as recorded, after any write in flight; `None` when there is none, or it is unreadable.
    pub async fn load(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        if !is_run_id(run_id) || self.0.is_deleted(run_id) {
            return Ok(None);
        }
        // A write in flight is the newest state: wait for it rather than read the file under it.
        self.0.written(run_id).await;
        Ok(self.0.read_run_file(run_id).await)
    }

    /// Whether a run with this id is recorded (readable or not); fails when that cannot be told.
    pub async fn exists(&self, run_id: &str) -> Result<bool> {
        if !is_run_id(run_id) || self.0.is_deleted(run_id) {
            return Ok(false);
        }
        match fs::stat(&self.0.run_file(run_id)).await {
            Ok(_) => Ok(true),
            Err(error) if error.code() == Some("ENOENT") => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The summary of a run the index knows (no I/O).
    pub fn summary_of(&self, run_id: &str) -> Option<WorkflowRunSummary> {
        self.0.entries.borrow().get(run_id).map(|entry| (*entry.summary).clone())
    }

    /// Runs whose status is queued/running.
    pub async fn list_unfinished(&self) -> Result<Vec<PersistedRun>> {
        let mut runs = Vec::new();
        let mut seen: IndexSet<String> = IndexSet::new();
        loop {
            let unfinished = |entry: &&IndexEntry| is_run_active(entry.summary.status) && !seen.contains(&entry.summary.id);
            let next = self.0.entries.borrow().values().find(unfinished).map(|entry| entry.summary.id.clone());
            let Some(run_id) = next else { return Ok(runs) };
            runs.extend(self.load(&run_id).await?);
            seen.insert(run_id);
        }
    }

    /// A page of a workflow's runs, newest first. An unknown cursor (a run swept meanwhile, a foreign id) reads as a first page.
    pub async fn list_for_workflow(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        let by_workflow = self.0.by_workflow.borrow();
        let list = by_workflow.get(workflow_id).map(Vec::as_slice).unwrap_or_default();
        let limit = opts.limit.clamp(1, 500) as usize;
        let before = opts.before.as_ref().filter(|before| !before.is_empty());
        let start = before.and_then(|before| list.iter().position(|summary| summary.id == *before)).map_or(0, |at| at + 1);
        let runs: Vec<_> = list.iter().skip(start).take(limit).map(|summary| (**summary).clone()).collect();
        let before = runs.last().filter(|_| start + limit < list.len()).map(|summary| summary.id.clone());
        Ok(ListWorkflowRunsResponse { runs, before })
    }

    /// The workflow's newest run.
    pub fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary> {
        self.0.by_workflow.borrow().get(workflow_id)?.first().map(|summary| (**summary).clone())
    }

    /// The workflow's queued and running runs, newest first.
    pub fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary> {
        let by_workflow = self.0.by_workflow.borrow();
        let runs = by_workflow.get(workflow_id).into_iter().flatten();
        runs.filter(|summary| is_run_active(summary.status)).map(|summary| (**summary).clone()).collect()
    }

    /// Appends to events.ndjson, in call order. Nothing for an invalid id or a deleted run.
    pub fn append_event(&self, run_id: &str, event: Map<String, Value>) -> Promise<Result<()>> {
        if !is_run_id(run_id) || self.0.is_deleted(run_id) {
            return Promise::resolved(Ok(()));
        }
        let line = format!("{}\n", json::stringify(&event));
        let previous = self.0.event_writes.borrow().get(run_id).cloned();
        let (inner, run_id) = (self.0.clone(), run_id.to_owned());
        let (store, id) = (inner.clone(), run_id.clone());
        let next = rt::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            if store.is_deleted(&id) {
                return Ok(());
            }
            fs::mkdir(&path::join(&[&store.dir, &id]), MkdirOptions::RECURSIVE).await?;
            let options = WriteFileOptions::default().mode(0o600);
            fs::append_file_with(&path::join(&[&store.dir, &id, "events.ndjson"]), line, options).await
        });
        inner.event_writes.borrow_mut().insert(run_id.clone(), next.clone());
        let written = next.clone();
        rt::spawn(async move {
            let landed = written.clone().await.is_ok();
            let mut writes = inner.event_writes.borrow_mut();
            if landed && writes.get(&run_id).is_some_and(|latest| latest.ptr_eq(&written)) {
                writes.shift_remove(&run_id);
            }
        })
        .detach();
        next
    }

    /// `<runsDir>/<runId>/nodes/<nodeId>/<attempt>`: the path only, nothing created. Fails on an invalid run id.
    pub fn attempt_path(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        if !is_run_id(run_id) {
            return Err(Error::new("Invalid run id"));
        }
        Ok(path::join(&[&self.0.dir, run_id, "nodes", &path_segment(node_id), &attempt.max(0).to_string()]))
    }

    /// The same, created (0700).
    pub async fn attempt_dir(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        let path = self.attempt_path(run_id, node_id, attempt)?;
        fs::mkdir(&path, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        Ok(path)
    }

    /// Writes a big output beside the attempt (`output.json`, 0600) and returns its path.
    pub async fn write_output_file(&self, run_id: &str, node_id: &str, attempt: i64, output: &Value) -> Result<String> {
        let path = path::join(&[&self.attempt_dir(run_id, node_id, attempt).await?, "output.json"]);
        write_file_atomic(&path, &json::stringify(output), 0o600, false, Default::default()).await?;
        Ok(path)
    }

    /// Reads one back; fails on a path outside the runs directory.
    pub async fn read_output_file(&self, path: &str) -> Result<Value> {
        let target = path::resolve(&[path]);
        let relative = path::relative(&self.0.dir, &target);
        if relative.is_empty() || relative.starts_with("../") || relative == ".." || path::is_absolute(&relative) {
            return Err(Error::new("An output file lies inside the workflow runs directory"));
        }
        json::parse(&fs::read_file_to_string(&target).await?)
    }

    /// Removes the workflow's runs, but those in `keep`.
    pub async fn delete_for_workflow(&self, workflow_id: &str, keep: Option<&IndexSet<String>>) -> Result<()> {
        let runs = self.0.by_workflow.borrow().get(workflow_id).cloned().unwrap_or_default();
        self.delete_runs(runs.iter().map(|run| run.id.clone()).filter(|id| !keep.is_some_and(|keep| keep.contains(id))).collect()).await;
        {
            let mut by_workflow = self.0.by_workflow.borrow_mut();
            if by_workflow.get(workflow_id).is_none_or(Vec::is_empty) {
                by_workflow.shift_remove(workflow_id);
            }
        }
        self.0.persist_index().detach();
        Ok(())
    }

    async fn delete_runs(&self, ids: Vec<String>) {
        rt::promise::all_settled(ids.into_iter().map(|id| self.0.clone().delete_run(id))).await;
    }

    /// Every workflow id with a run on record (a deleted workflow's kept runs included).
    pub fn workflow_ids(&self) -> Vec<String> {
        self.0.by_workflow.borrow().keys().cloned().collect()
    }

    /// Retention: the newest `runs_per_workflow` and nothing older than `run_retention_days`; never an active run, nor one whose temporary
    /// project is still there (its record is the only thing that names the project).
    pub async fn sweep(&self) -> Result<()> {
        let cutoff = (date::now() - WORKFLOW_LIMITS.run_retention_days * 86_400_000) as f64;
        let doomed = |(position, run): (usize, &Rc<WorkflowRunSummary>)| {
            // A run still holding a temporary project is kept until the sweeper deletes the project (`delete_after`): its record is the only
            // thing that names the project, so dropping it first would leak the directory for good (a failing schedule passes 100 runs in
            // hours).
            let holds_project = run.temp_project.as_ref().is_some_and(|project| !project.deleted);
            if is_run_active(run.status) || holds_project {
                return None;
            }
            let too_old = date::parse(run.ended_at.as_ref().unwrap_or(&run.queued_at)) < cutoff;
            (position >= WORKFLOW_LIMITS.runs_per_workflow || too_old).then(|| run.id.clone())
        };
        let ids: Vec<String> = self.0.by_workflow.borrow().values().flat_map(|list| list.iter().enumerate().filter_map(doomed)).collect();
        if !ids.is_empty() {
            self.delete_runs(ids).await;
            self.0.persist_index().detach();
        }
        Ok(())
    }

    /// Waits for every write started or queued so far. Never fails.
    pub async fn flush(&self) {
        let mut writes: Vec<_> = self.0.writers.borrow().values().map(|writer| writer.borrow().writing.clone()).collect();
        writes.extend(self.0.event_writes.borrow().values().cloned());
        rt::promise::all_settled(writes).await;
        let index = self.0.index_writing.borrow().clone();
        index.await;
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

#[cfg(test)]
#[path = "run_store_test.rs"]
mod run_store_test;
