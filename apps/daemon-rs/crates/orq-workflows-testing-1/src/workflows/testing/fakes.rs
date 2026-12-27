//! Port of apps/daemon/src/workflows/testing/fakes.ts
//!
//! In-memory fakes of the engine's neighbours, for tests (never used by production code). The [`RunStore`] fake is faithful to the contract:
//! deep copies in and out, `list_unfinished` by status, newest-first pages with a `before` cursor, active/latest summaries.
//!
//! In this port:
//! - Every fake is an `Rc<Self>` that coerces to the contract's `Rc<dyn …>`; a TS `readonly` collection is a `pub RefCell`.
//! - Where a TS test subclasses a fake or replaces a method on an instance, the fake has a [`Patched`] field (`run_store.on_save`).
//! - JSON arguments with a default take `None` or a `json!({…})`.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ListWorkflowRunsResponse, Workflow, WorkflowEdge, WorkflowNode, WorkflowNodeType, WorkflowRunSummary, WorkflowSecretName, WorkflowSecretScope,
    default_node_config, is_run_active,
};
use orq_config_3::config_pkg::WORKFLOW_RECORD_SCHEMA;
use orq_workflows_1::workflows::contracts::{
    Clock, ClockTimer, CreateTempProject, ListRunsOptions, MintId, NodeExecutionContext, NodeExecutor, NodeResult, PersistedRun, ProjectContext,
    ProjectOps, RunStore, SandboxExit, SandboxHandle, SandboxRunner, SandboxSpawnRequest, SandboxWaitOptions, SecretResolver, SecretStore,
    WorkflowLogger, WorkflowStore,
};
use orq_workflows_2::workflows::run_context::to_run_summary;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, mkdir};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::{Deferred, Error, LocalBoxFuture, Result, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What a [`Patched`] method runs first: `Ok(None)` goes on with the fake's own method (TS's `super.save(run)`), `Ok(Some(answer))` answers in
/// its place, an error fails the call.
pub type Patch<A, R> = Rc<dyn Fn(A) -> LocalBoxFuture<'static, Result<Option<R>>>>;

/// A method of a fake that a test may hold, fail or replace: TS's subclass override, or `projects.createTemp = async (input) => …`.
/// Unpatched it does nothing, and adds no wait.
pub struct Patched<A, R>(RefCell<Option<Patch<A, R>>>);
impl<A, R> Default for Patched<A, R> {
    fn default() -> Self {
        Self(RefCell::new(None))
    }
}
impl<A, R> Patched<A, R> {
    /// Every later call runs `patch` first.
    pub fn set<F: Future<Output = Result<Option<R>>> + 'static>(&self, patch: impl Fn(A) -> F + 'static) {
        self.replace(Some(Rc::new(move |args| Box::pin(patch(args)))));
    }
    /// The fake's own method again.
    pub fn clear(&self) {
        self.replace(None);
    }
    fn replace(&self, patch: Option<Patch<A, R>>) {
        // The old one is dropped outside the borrow.
        let _old = self.0.replace(patch);
    }
    /// What the patch says of this call; `None` without one.
    async fn answer(&self, args: A) -> Result<Option<R>> {
        let patch = self.0.borrow().clone();
        match patch {
            Some(patch) => patch(args).await,
            None => Ok(None),
        }
    }
}

// Time

/// How many steps every ready task takes per turn. A `setImmediate` turn first drains ALL of Node's microtasks, however long the promise
/// chain; here each link between two tasks takes a step of its own.
const STEPS_PER_TURN: usize = 25;

/// `flush()`: lets every pending promise chain run (30 macrotask turns; no wall-clock wait).
pub async fn flush() {
    flush_rounds(30).await
}

/// `flush(rounds)`.
pub async fn flush_rounds(rounds: usize) {
    for _ in 0..rounds {
        rt::promise::after_microtasks(STEPS_PER_TURN).await;
        rt::promise::tick().await;
    }
}

struct ManualTimer {
    at: i64,
    seq: u64,
    f: Box<dyn FnOnce()>,
}

/// A clock that only moves when told to; timers fire in order, promise chains settling between them.
pub struct ManualClock {
    current: Cell<i64>,
    seq: Cell<u64>,
    /// Shared with each timer's `cancel`.
    timers: Rc<RefCell<Vec<ManualTimer>>>,
}
impl ManualClock {
    /// A clock at 2026-09-28T10:00:00.000Z.
    pub fn new() -> Rc<Self> {
        Self::starting_at("2026-09-28T10:00:00.000Z")
    }
    /// A clock at `start`, an ISO instant.
    #[track_caller]
    pub fn starting_at(start: &str) -> Rc<Self> {
        let ms = rt::date::parse_ms(start).unwrap_or_else(|| panic!("ManualClock: {start} is no date"));
        Rc::new(Self { current: Cell::new(ms), seq: Cell::new(0), timers: Rc::default() })
    }
    /// Move time forward by `ms`, firing every timer due on the way (and those they arm within the window).
    pub async fn advance(&self, ms: i64) {
        let target = self.current.get() + ms;
        flush().await;
        while let Some(due) = self.take_due(target) {
            self.current.set(self.current.get().max(due.at));
            (due.f)();
            flush().await;
        }
        self.current.set(target);
        flush().await;
    }
    /// The first timer due by `target`, no longer armed.
    fn take_due(&self, target: i64) -> Option<ManualTimer> {
        let mut timers = self.timers.borrow_mut();
        let (index, _) = timers.iter().enumerate().filter(|(_, timer)| timer.at <= target).min_by_key(|(_, timer)| (timer.at, timer.seq))?;
        Some(timers.remove(index))
    }
    /// Jump the wall clock without firing anything (a daemon that was down).
    pub fn jump(&self, ms: i64) {
        self.current.set(self.current.get() + ms);
    }
}
impl Clock for ManualClock {
    fn now(&self) -> Date {
        Date::from_ms(self.current.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        let seq = self.seq.get();
        self.seq.set(seq + 1);
        self.timers.borrow_mut().push(ManualTimer { at: self.current.get() + ms.max(0), seq, f });
        let timers = self.timers.clone();
        ClockTimer::new(move || {
            let index = timers.borrow().iter().position(|timer| timer.seq == seq);
            // Dropped outside the borrow.
            let _cancelled = index.map(|index| timers.borrow_mut().remove(index));
        })
    }
}

/// A line a [`SilentLogger`] kept.
#[derive(Clone, Debug, PartialEq)]
pub struct LogLine {
    /// `debug`, `info`, `warn` or `error`.
    pub level: &'static str,
    pub msg: String,
    pub meta: Option<Value>,
}

/// A logger that prints nothing and keeps its lines.
#[derive(Debug, Default)]
pub struct SilentLogger {
    pub lines: RefCell<Vec<LogLine>>,
}
impl SilentLogger {
    fn at(&self, level: &'static str, msg: &str, meta: Value) {
        self.lines.borrow_mut().push(LogLine { level, msg: msg.into(), meta: Some(meta).filter(|meta| !meta.is_null()) });
    }
}
impl WorkflowLogger for SilentLogger {
    fn debug(&self, msg: &str, meta: Value) {
        self.at("debug", msg, meta)
    }
    fn info(&self, msg: &str, meta: Value) {
        self.at("info", msg, meta)
    }
    fn warn(&self, msg: &str, meta: Value) {
        self.at("warn", msg, meta)
    }
    fn error(&self, msg: &str, meta: Value) {
        self.at("error", msg, meta)
    }
}

/// A new [`SilentLogger`].
pub fn silent_logger() -> Rc<SilentLogger> {
    Rc::default()
}

/// Mints `<prefix>-0001`, `<prefix>-0002`, … (TS's default prefix is `id`).
pub fn sequential_ids(prefix: &str) -> MintId {
    let (prefix, n) = (prefix.to_owned(), Cell::new(0));
    Rc::new(move || {
        n.set(n.get() + 1);
        format!("{prefix}-{:04}", n.get())
    })
}

// Definitions

/// A block named after its id, with the keys of `config` over its type's default config: `node("A", Code, None)`. Its other fields go by
/// struct update: `WorkflowNode { disabled: Some(true), ..node("A", Code, None) }`. Panics when the config does not fit the type.
#[track_caller]
pub fn node(id: &str, r#type: WorkflowNodeType, config: impl Into<Option<Value>>) -> WorkflowNode {
    node_with(id, r#type, config, None)
}

/// [`node`] with TS's fourth argument: `extra` holds the block's other wire keys (`name`, `disabled`, `retry`, …).
#[track_caller]
pub fn node_with(id: &str, r#type: WorkflowNodeType, config: impl Into<Option<Value>>, extra: impl Into<Option<Value>>) -> WorkflowNode {
    let mut record = json!({ "id": id, "name": id, "position": { "x": 0, "y": 0 } });
    let merged = {
        let mut merged = json::to_value(&default_node_config(r#type));
        // The enum writes `{ type, config }`.
        let mut defaults = merged.get_mut("config").map(Value::take).unwrap_or_else(|| json!({}));
        spread_all(&mut defaults, config.into());
        defaults
    };
    spread_all(&mut record, extra.into());
    spread_all(&mut record, Some(json!({ "type": r#type, "config": merged })));
    json::from_value(record).unwrap_or_else(|error| panic!("node {id}: {}", error.message()))
}

/// `{ ...target, ...source }`, in place.
fn spread_all(target: &mut Value, source: Option<Value>) {
    if let (Value::Object(target), Some(source)) = (target, source) {
        json::spread(target, &source);
    }
}

/// The edge `<source>-success-<target>`.
pub fn edge(source: &str, target: &str) -> WorkflowEdge {
    edge_on(source, target, "success")
}

/// The edge `<source>-<source_handle>-<target>`. Another id, or a loop: `WorkflowEdge { id, r#loop, ..edge_on(…) }`.
pub fn edge_on(source: &str, target: &str, source_handle: &str) -> WorkflowEdge {
    WorkflowEdge {
        id: format!("{source}-{source_handle}-{target}"),
        source: source.into(),
        source_handle: source_handle.into(),
        target: target.into(),
        r#loop: None,
        extra: Map::new(),
    }
}

/// The enabled workflow `id` ("Workflow `id`", in `/w/ws/app`, UTC) of these blocks. The keys of `overrides` replace the record's, but
/// `settings`, which is merged. Panics when that is no valid workflow.
#[track_caller]
pub fn workflow(id: &str, nodes: Vec<WorkflowNode>, edges: Vec<WorkflowEdge>, overrides: impl Into<Option<Value>>) -> Rc<Workflow> {
    let mut overrides = overrides.into().unwrap_or_else(|| json!({}));
    let mut take = |key: &str| overrides.as_object_mut().and_then(|overrides| overrides.shift_remove(key)).filter(|value| !value.is_null());
    let name = take("name").unwrap_or_else(|| format!("Workflow {id}").into());
    let mut settings = json!({ "timezone": "UTC" });
    spread_all(&mut settings, take("settings"));
    let mut record = json!({
        "id": id,
        "name": name,
        "enabled": true,
        "revision": 1,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": settings,
        "nodes": nodes,
        "edges": edges,
        "createdAt": "2026-09-28T09:00:00.000Z",
        "updatedAt": "2026-09-28T09:00:00.000Z",
    });
    spread_all(&mut record, Some(overrides));
    Rc::new(WORKFLOW_RECORD_SCHEMA.parse_as(&record).unwrap_or_else(|error| panic!("workflow {id}: {error}")))
}

/// The definitions in memory.
#[derive(Default)]
pub struct InMemoryWorkflowStore {
    records: RefCell<IndexMap<String, Rc<Workflow>>>,
    changed: Emitter<Rc<Workflow>>,
    deleted: Emitter<String>,
}
impl InMemoryWorkflowStore {
    pub fn new(initial: impl IntoIterator<Item = Rc<Workflow>>) -> Rc<Self> {
        let records = initial.into_iter().map(|record| (record.id.clone(), record)).collect();
        Rc::new(Self { records: RefCell::new(records), ..Self::default() })
    }
    /// Stores `record` (a new one last) and tells the `on_changed` listeners.
    pub fn put(&self, record: impl Into<Rc<Workflow>>) {
        let record = record.into();
        self.records.borrow_mut().insert(record.id.clone(), record.clone());
        self.changed.emit(&record);
    }
    /// Forgets `id` and tells the `on_deleted` listeners, whether it was there or not.
    pub fn remove(&self, id: &str) {
        self.records.borrow_mut().shift_remove(id);
        self.deleted.emit(&id.to_owned());
    }
}
impl WorkflowStore for InMemoryWorkflowStore {
    fn list(&self) -> Vec<Rc<Workflow>> {
        self.records.borrow().values().cloned().collect()
    }
    fn get(&self, id: &str) -> Option<Rc<Workflow>> {
        self.records.borrow().get(id).cloned()
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&Rc<Workflow>)>) -> Subscription {
        self.changed.on(move |workflow| listener(workflow))
    }
    fn on_deleted(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.deleted.on(move |id| listener(id))
    }
}

/// The secrets in memory.
#[derive(Default)]
pub struct InMemorySecretStore {
    /// By name.
    pub global: RefCell<IndexMap<String, String>>,
    /// By workflow id, then name.
    pub scoped: RefCell<IndexMap<String, IndexMap<String, String>>>,
}
impl InMemorySecretStore {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
}
impl SecretResolver for InMemorySecretStore {
    fn resolve(&self, workflow_id: &str) -> IndexMap<String, String> {
        let mut out = self.global.borrow().clone();
        out.extend(self.scoped.borrow().get(workflow_id).cloned().unwrap_or_default());
        out
    }
}
#[async_trait(?Send)]
impl SecretStore for InMemorySecretStore {
    fn list(&self, workflow_id: Option<&str>) -> Vec<WorkflowSecretName> {
        let row = |(name, value): (&String, &String), workflow_id: Option<&str>| WorkflowSecretName {
            name: name.clone(),
            scope: if workflow_id.is_some() { WorkflowSecretScope::Workflow } else { WorkflowSecretScope::Global },
            workflow_id: workflow_id.map(str::to_owned),
            updated_at: "2026-09-28T09:00:00.000Z".into(),
            short: str16::len(value) < 4,
        };
        let mut out: Vec<_> = self.global.borrow().iter().map(|secret| row(secret, None)).collect();
        if let Some(id) = workflow_id.filter(|id| !id.is_empty()) {
            out.extend(self.scoped.borrow().get(id).into_iter().flatten().map(|secret| row(secret, Some(id))));
        }
        out
    }
    async fn set(&self, name: &str, value: &str, workflow_id: Option<&str>) -> Result<()> {
        match workflow_id {
            None => self.global.borrow_mut().insert(name.into(), value.into()),
            Some(id) => self.scoped.borrow_mut().entry(id.into()).or_default().insert(name.into(), value.into()),
        };
        Ok(())
    }
    async fn delete(&self, name: &str, workflow_id: Option<&str>) -> Result<bool> {
        Ok(match workflow_id {
            None => self.global.borrow_mut().shift_remove(name).is_some(),
            Some(id) => self.scoped.borrow_mut().get_mut(id).is_some_and(|map| map.shift_remove(name).is_some()),
        })
    }
    async fn delete_for_workflow(&self, workflow_id: &str) -> Result<()> {
        self.scoped.borrow_mut().shift_remove(workflow_id);
        Ok(())
    }
}

// Runs

/// The runs in memory.
#[derive(Default)]
pub struct InMemoryRunStore {
    /// By run id.
    pub runs: RefCell<IndexMap<String, PersistedRun>>,
    /// By run id.
    pub events: RefCell<IndexMap<String, Vec<Map<String, Value>>>>,
    /// The outputs written, by path.
    pub files: RefCell<IndexMap<String, Value>>,
    pub on_create: Patched<PersistedRun, ()>,
    /// Given a copy of the run, taken before any wait.
    pub on_save: Patched<PersistedRun, ()>,
    /// Given the run id. `Some(None)` answers that there is no such run.
    pub on_load: Patched<String, Option<PersistedRun>>,
    /// Given the run id.
    pub on_exists: Patched<String, bool>,
    root: Option<String>,
}
impl InMemoryRunStore {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// With a root, `attempt_dir` creates real directories (for the real sandbox).
    pub fn with_root(root: &str) -> Rc<Self> {
        Rc::new(Self { root: Some(root.into()), ..Self::default() })
    }
    /// The workflow's runs, newest first.
    fn sorted(&self, workflow_id: &str) -> Vec<PersistedRun> {
        let mut runs: Vec<_> = self.runs.borrow().values().filter(|run| run.workflow_id == workflow_id).cloned().collect();
        runs.sort_by(|x, y| y.queued_at.cmp(&x.queued_at).then_with(|| y.id.cmp(&x.id)));
        runs
    }
    fn attempt_path(&self, run_id: &str, node_id: &str, attempt: i64) -> String {
        join(&[self.root.as_deref().unwrap_or("/mem/workflow-runs"), run_id, "nodes", node_id, &attempt.to_string()])
    }
}
#[async_trait(?Send)]
impl RunStore for InMemoryRunStore {
    async fn create(&self, run: &PersistedRun) -> Result<()> {
        let run = run.clone();
        if self.on_create.answer(run.clone()).await?.is_some() {
            return Ok(());
        }
        if self.runs.borrow().contains_key(&run.id) {
            return Err(Error::new(format!("run {} exists", run.id)));
        }
        self.runs.borrow_mut().insert(run.id.clone(), run);
        Ok(())
    }
    async fn save(&self, run: &PersistedRun) -> Result<()> {
        let run = run.clone();
        if self.on_save.answer(run.clone()).await?.is_none() {
            self.runs.borrow_mut().insert(run.id.clone(), run);
        }
        Ok(())
    }
    async fn load(&self, run_id: &str) -> Result<Option<PersistedRun>> {
        if let Some(answer) = self.on_load.answer(run_id.to_owned()).await? {
            return Ok(answer);
        }
        Ok(self.runs.borrow().get(run_id).cloned())
    }
    async fn exists(&self, run_id: &str) -> Result<bool> {
        if let Some(answer) = self.on_exists.answer(run_id.to_owned()).await? {
            return Ok(answer);
        }
        Ok(self.runs.borrow().contains_key(run_id))
    }
    async fn list_unfinished(&self) -> Result<Vec<PersistedRun>> {
        Ok(self.runs.borrow().values().filter(|run| is_run_active(run.status)).cloned().collect())
    }
    async fn list_for_workflow(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        let mut runs = self.sorted(workflow_id);
        if let Some(before) = &opts.before {
            let index = runs.iter().position(|run| run.id == *before);
            runs = index.map_or_else(Vec::new, |index| runs.split_off(index + 1));
        }
        let limit = usize::try_from(opts.limit).unwrap_or(0);
        let page = &runs[..limit.min(runs.len())];
        let before = page.last().filter(|_| runs.len() > limit).map(|run| run.id.clone());
        Ok(ListWorkflowRunsResponse { runs: page.iter().map(to_run_summary).collect(), before })
    }
    fn latest_for_workflow(&self, workflow_id: &str) -> Option<WorkflowRunSummary> {
        self.sorted(workflow_id).first().map(to_run_summary)
    }
    fn active_for_workflow(&self, workflow_id: &str) -> Vec<WorkflowRunSummary> {
        self.sorted(workflow_id).iter().filter(|run| is_run_active(run.status)).map(to_run_summary).collect()
    }
    async fn append_event(&self, run_id: &str, event: Map<String, Value>) -> Result<()> {
        self.events.borrow_mut().entry(run_id.into()).or_default().push(event);
        Ok(())
    }
    async fn attempt_dir(&self, run_id: &str, node_id: &str, attempt: i64) -> Result<String> {
        let dir = self.attempt_path(run_id, node_id, attempt);
        if self.root.as_ref().is_some_and(|root| !root.is_empty()) {
            mkdir(&dir, MkdirOptions { recursive: true, ..MkdirOptions::default() }).await?;
        }
        Ok(dir)
    }
    async fn write_output_file(&self, run_id: &str, node_id: &str, attempt: i64, output: &Value) -> Result<String> {
        let path = join(&[&self.attempt_path(run_id, node_id, attempt), "output.json"]);
        self.files.borrow_mut().insert(path.clone(), output.clone());
        Ok(path)
    }
    async fn read_output_file(&self, path: &str) -> Result<Value> {
        self.files.borrow().get(path).cloned().ok_or_else(|| Error::new(format!("no output file {path}")))
    }
    async fn delete_for_workflow(&self, workflow_id: &str, keep: Option<&IndexSet<String>>) -> Result<()> {
        self.runs.borrow_mut().retain(|id, run| run.workflow_id != workflow_id || keep.is_some_and(|keep| keep.contains(id)));
        Ok(())
    }
    fn workflow_ids(&self) -> Vec<String> {
        self.runs.borrow().values().map(|run| run.workflow_id.clone()).collect::<IndexSet<_>>().into_iter().collect()
    }
    async fn sweep(&self) -> Result<()> {
        Ok(())
    }
}

// Projects

/// Projects that exist only as paths.
pub struct FakeProjects {
    /// Starts with `/w/ws/app`.
    pub existing: RefCell<IndexSet<String>>,
    pub created: RefCell<Vec<CreateTempProject>>,
    /// Paths.
    pub deleted: RefCell<Vec<String>>,
    /// What `create_temp` fails with, while set.
    pub fail_create: RefCell<Option<Error>>,
    /// The current branch of every project. Starts as `main`.
    pub branch: RefCell<Option<String>>,
    pub on_create_temp: Patched<CreateTempProject, ProjectContext>,
    /// Given the path.
    pub on_delete_project: Patched<String, ()>,
    /// Given the path. `Some(None)` answers that there is no branch.
    pub on_current_branch: Patched<String, Option<String>>,
}
impl FakeProjects {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            existing: RefCell::new(IndexSet::from(["/w/ws/app".to_owned()])),
            created: RefCell::default(),
            deleted: RefCell::default(),
            fail_create: RefCell::default(),
            branch: RefCell::new(Some("main".into())),
            on_create_temp: Patched::default(),
            on_delete_project: Patched::default(),
            on_current_branch: Patched::default(),
        })
    }
}
#[async_trait(?Send)]
impl ProjectOps for FakeProjects {
    async fn resolve_existing(&self, project_path: &str) -> Result<Option<ProjectContext>> {
        if !self.existing.borrow().contains(project_path) {
            return Ok(None);
        }
        let mut parts = project_path.rsplit('/').map(str::to_owned);
        let name = parts.next().unwrap_or_default();
        Ok(Some(ProjectContext { path: project_path.into(), name, workspace: parts.next().unwrap_or_default(), temp: false }))
    }
    async fn create_temp(&self, input: CreateTempProject) -> Result<ProjectContext> {
        if let Some(answer) = self.on_create_temp.answer(input.clone()).await? {
            return Ok(answer);
        }
        if let Some(error) = &*self.fail_create.borrow() {
            return Err(error.clone());
        }
        let CreateTempProject { workspace, name, .. } = input.clone();
        self.created.borrow_mut().push(input);
        let path = format!("/w/{workspace}/{name}");
        self.existing.borrow_mut().insert(path.clone());
        Ok(ProjectContext { path, name, workspace, temp: true })
    }
    async fn delete_project(&self, path: &str) -> Result<()> {
        if self.on_delete_project.answer(path.to_owned()).await?.is_some() {
            return Ok(());
        }
        self.deleted.borrow_mut().push(path.into());
        self.existing.borrow_mut().shift_remove(path);
        Ok(())
    }
    fn temp_path_for(&self, workspace: &str, name: &str) -> String {
        format!("/w/{workspace}/{name}")
    }
    async fn git_status_short(&self, _path: &str, _max_bytes: i64) -> Result<String> {
        Ok(String::new())
    }
    async fn current_branch(&self, path: &str) -> Result<Option<String>> {
        if let Some(answer) = self.on_current_branch.answer(path.to_owned()).await? {
            return Ok(answer);
        }
        Ok(self.branch.borrow().clone())
    }
}

// Sandbox

/// A process of a [`FakeSandbox`].
pub struct FakeProcess {
    pub handle: SandboxHandle,
    pub request: SandboxSpawnRequest,
    pub alive: Cell<bool>,
    pub exit: RefCell<Option<SandboxExit>>,
    waiters: RefCell<Vec<Deferred<SandboxExit>>>,
}

/// A sandbox whose processes end when the test says so.
pub struct FakeSandbox {
    /// Every process spawned, in order.
    pub processes: RefCell<Vec<Rc<FakeProcess>>>,
    /// Pids.
    pub killed: RefCell<Vec<i64>>,
    pub on_spawn: Patched<SandboxSpawnRequest, SandboxHandle>,
    /// Pids count from 1000.
    next_pid: Cell<i64>,
    /// What an abort listener of `wait` holds.
    me: std::rc::Weak<Self>,
}
impl FakeSandbox {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            processes: RefCell::default(),
            killed: RefCell::default(),
            on_spawn: Patched::default(),
            next_pid: Cell::new(1000),
            me: me.clone(),
        })
    }
    /// End a process (its exit.json is "written"); nothing when it has ended. Panics (TS throws) on an unknown pid.
    #[track_caller]
    pub fn finish(&self, pid: i64, exit: SandboxExit) {
        let process = self.find(pid).unwrap_or_else(|error| panic!("{}", error.message()));
        if process.exit.borrow().is_some() {
            return;
        }
        *process.exit.borrow_mut() = Some(exit.clone());
        process.alive.set(false);
        for waiter in process.waiters.take() {
            waiter.resolve(exit.clone());
        }
    }
    /// The process vanished (with or without a recorded exit), as seen by a restarted daemon. Panics (TS throws) on an unknown pid.
    #[track_caller]
    pub fn vanish(&self, pid: i64, exit: Option<SandboxExit>) {
        let process = self.find(pid).unwrap_or_else(|error| panic!("{}", error.message()));
        process.alive.set(false);
        *process.exit.borrow_mut() = exit;
    }
    fn find(&self, pid: i64) -> Result<Rc<FakeProcess>> {
        let found = self.processes.borrow().iter().find(|process| process.handle.pid == pid).cloned();
        found.ok_or_else(|| Error::new(format!("no fake process {pid}")))
    }
    /// The first process spawned for `attempt_dir`.
    fn of_attempt(&self, attempt_dir: &str) -> Option<Rc<FakeProcess>> {
        self.processes.borrow().iter().find(|process| process.handle.attempt_dir == attempt_dir).cloned()
    }
    /// The process spawned last. Panics (TS throws) when there is none.
    #[track_caller]
    pub fn last(&self) -> Rc<FakeProcess> {
        self.processes.borrow().last().cloned().expect("no process spawned")
    }
}
#[async_trait(?Send)]
impl SandboxRunner for FakeSandbox {
    async fn spawn(&self, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        if let Some(answer) = self.on_spawn.answer(request.clone()).await? {
            return Ok(answer);
        }
        let pid = self.next_pid.get();
        self.next_pid.set(pid + 1);
        let handle = SandboxHandle { pid, starttime: 42, attempt_dir: request.attempt_dir.clone() };
        self.processes.borrow_mut().push(Rc::new(FakeProcess {
            handle: handle.clone(),
            request,
            alive: Cell::new(true),
            exit: RefCell::default(),
            waiters: RefCell::default(),
        }));
        Ok(handle)
    }
    async fn wait(&self, handle: &SandboxHandle, opts: SandboxWaitOptions) -> Result<SandboxExit> {
        let process = self.find(handle.pid)?;
        if let Some(exit) = &*process.exit.borrow() {
            return Ok(exit.clone());
        }
        let ended = Deferred::new();
        process.waiters.borrow_mut().push(ended.clone());
        let (me, pid) = (self.me.clone(), handle.pid);
        let on_abort = move || {
            let Some(me) = me.upgrade() else { return };
            me.killed.borrow_mut().push(pid);
            me.finish(pid, SandboxExit { cancelled: Some(true), ..terminated() });
        };
        if opts.signal.aborted() {
            on_abort();
        } else {
            opts.signal.on_abort(move |_| on_abort());
        }
        if let Some(on_logs) = &opts.on_logs {
            on_logs(1, 0);
        }
        Ok(ended.promise().await)
    }
    fn is_alive(&self, handle: &SandboxHandle) -> bool {
        self.processes.borrow().iter().find(|process| process.handle.pid == handle.pid).is_some_and(|process| process.alive.get())
    }
    async fn read_handle(&self, attempt_dir: &str) -> Result<Option<SandboxHandle>> {
        Ok(self.of_attempt(attempt_dir).map(|process| process.handle.clone()))
    }
    async fn read_exit(&self, attempt_dir: &str) -> Result<Option<SandboxExit>> {
        Ok(self.of_attempt(attempt_dir).and_then(|process| process.exit.borrow().clone()))
    }
    async fn kill(&self, handle: &SandboxHandle) -> Result<()> {
        self.killed.borrow_mut().push(handle.pid);
        self.find(handle.pid)?;
        self.finish(handle.pid, terminated());
        Ok(())
    }
}

/// `{ code: null, signal: "SIGTERM", timedOut: false, stdoutBytes: 0, stderrBytes: 0 }`.
fn terminated() -> SandboxExit {
    SandboxExit { signal: Some("SIGTERM".into()), ..SandboxExit::default() }
}

// Controllable executors

/// A call of a [`ControlledExecutor`], waiting for the test.
pub struct PendingCall {
    pub ctx: Rc<NodeExecutionContext>,
    result: Deferred<NodeResult>,
}
impl PendingCall {
    /// Ends the call; ignored when it has ended.
    pub fn resolve(&self, result: NodeResult) {
        self.result.resolve(result);
    }
}

/// An executor whose every call waits for the test: `calls` lists them in order; `resolve` ends one. An aborted call answers `Cancelled` by
/// itself.
pub struct ControlledExecutor {
    r#type: WorkflowNodeType,
    pub calls: RefCell<Vec<Rc<PendingCall>>>,
}
impl ControlledExecutor {
    /// `calls.length`.
    pub fn count(&self) -> usize {
        self.calls.borrow().len()
    }
    /// The first call of the block `id`. Panics when there was none.
    #[track_caller]
    pub fn call_of(&self, id: &str) -> Rc<PendingCall> {
        self.calls.borrow().iter().find(|call| call.ctx.node.id == id).cloned().unwrap_or_else(|| panic!("{id} was not called"))
    }
    /// `calls[index]!`. Panics when there was no such call.
    #[track_caller]
    pub fn call(&self, index: usize) -> Rc<PendingCall> {
        let calls = self.calls.borrow();
        calls.get(index).cloned().unwrap_or_else(|| panic!("no call {index}: there were {}", calls.len()))
    }
}
#[async_trait(?Send)]
impl NodeExecutor for ControlledExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        self.r#type
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        let call = Rc::new(PendingCall { ctx: ctx.clone(), result: Deferred::new() });
        self.calls.borrow_mut().push(call.clone());
        let ended = call.result.promise();
        ctx.signal.on_abort(move |_| call.resolve(NodeResult::Cancelled));
        Ok(ended.await)
    }
}

/// A [`ControlledExecutor`] of the blocks of one type.
pub fn controlled_executor(r#type: WorkflowNodeType) -> Rc<ControlledExecutor> {
    Rc::new(ControlledExecutor { r#type, calls: RefCell::default() })
}
