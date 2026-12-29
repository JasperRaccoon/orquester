//! Port of apps/daemon/src/knowledge/linking/service.test.ts
use super::super::pair_checks::PAIR_CHECK_BODY_CHARS;
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    KnowledgeConcept, KnowledgeConceptRef, KnowledgeEntry, KnowledgeEntryMeta, KnowledgeGraphTotals, KnowledgeSessionOwner, KnowledgeSettings,
    WorkflowSessionOwner,
};
use orq_config_3::config_pkg::{
    KnowledgeConceptMergeCheck, empty_knowledge_linking_state, knowledge_mykg_input_dir, parse_knowledge_linking_state, serialize_knowledge_linking_state,
};
use orq_knowledge_linking_1::knowledge::linking::context::CONTEXT_HEADING;
use orq_knowledge_linking_1::knowledge::linking::inbox::MAX_REFUSALS;
use orq_knowledge_linking_1::knowledge::linking::testing::{
    AnswerFor, FAKE_RUNTIME, FakeAccountBehaviour, FakeWorkerInput, FakeWorkerMode, FakeWorkerPort, FakeWorkerPortOptions, FakeWorkerTools, MykgTaskInput,
    default_answer, fake_spawn, write_mykg_task,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryMirror, KnowledgePairChecksPort, KnowledgeRuntime, KnowledgeVectorIndex};
use orq_knowledge_search_1::knowledge::search::concept_merge_checks::{
    ConceptCheckBars, ConceptCheckMerges, ConceptMergeCheckSource, ConceptMergeCheckSourceOptions,
};
use orq_knowledge_search_1::knowledge::search::concept_merges::{ConceptCheckState, ConceptMergeThresholds};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptVectorSet;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FAKE_THRESHOLDS, FakeVectorIndex, around, axis};
use orq_knowledge_search_1::knowledge::search::graph::GraphConcept;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async, flush_async_rounds};
use rt::process::{ChildParts, ChildProcess, SIGKILL, SIGTERM, Signal};
use rt::stream::PassThrough;
use rt::testing::{TempDir, read_json, temp_dir, write as write_in};
use rt::{LocalBoxFuture, re};
use std::collections::HashMap;

/// What a test started; a test ends with [`stop_all`]. A failed one leaves here the fake myKG processes to kill.
#[derive(Default)]
struct Started {
    services: RefCell<Vec<Rc<KnowledgeLinkingService>>>,
    children: RefCell<Vec<ChildProcess>>,
}
impl Drop for Started {
    fn drop(&mut self) {
        for child in self.children.take() {
            if let Some(pid) = child.pid.filter(|_| child.is_running()) {
                let _ = rt::process::kill(pid, SIGKILL);
            }
        }
    }
}
thread_local! {
    static STARTED: Started = Started::default();
}
/// TS's `afterEach`.
async fn stop_all() {
    let services = STARTED.with(|started| started.services.take());
    for service in services.iter().rev() {
        service.stop().await;
        service.pair_checks_idle().await;
    }
}

// Fakes of the other modules' ports

struct FakeStore {
    input_dir: String,
    metas: RefCell<IndexMap<String, Rc<KnowledgeEntryMeta>>>,
    link_states: RefCell<HashMap<String, KnowledgeLinkState>>,
    bodies: RefCell<HashMap<String, String>>,
    link_contexts: RefCell<HashMap<String, i64>>,
    /// Linking-context writes fail (a disk error, a file that does not read back).
    fail_contexts: bool,
    /// Link-state writes fail.
    fail_states: Cell<bool>,
}
impl FakeStore {
    fn new(appdir: &TempDir, fail_contexts: bool) -> Rc<Self> {
        Rc::new(Self {
            input_dir: knowledge_mykg_input_dir(appdir.path(), None),
            metas: RefCell::default(),
            link_states: RefCell::default(),
            bodies: RefCell::default(),
            link_contexts: RefCell::default(),
            fail_contexts,
            fail_states: Cell::new(false),
        })
    }
    fn link_state(&self, id: &str) -> Option<KnowledgeLinkState> {
        self.link_states.borrow().get(id).copied()
    }
    fn context_of(&self, id: &str) -> Option<i64> {
        self.link_contexts.borrow().get(id).copied()
    }
    async fn put(&self, id: &str, body: &str) -> KnowledgeEntryChange {
        let kind = if self.metas.borrow().contains_key(id) { KnowledgeEntryChangeKind::Edited } else { KnowledgeEntryChangeKind::Added };
        fs::mkdir(&self.input_dir, MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&path::join(&[&self.input_dir, &format!("{id}.md")]), body).await.unwrap();
        self.bodies.borrow_mut().insert(id.into(), body.into());
        let meta = KnowledgeEntryMeta {
            id: id.into(),
            title: id.into(),
            kind: "note".into(),
            saved_at: "t".into(),
            updated_at: "t".into(),
            content_hash: crypto::sha256_hex(body),
            link_state: KnowledgeLinkState::Pending,
            ..Default::default()
        };
        self.metas.borrow_mut().insert(id.into(), Rc::new(meta));
        change(kind, id)
    }
    async fn remove(&self, id: &str) -> KnowledgeEntryChange {
        self.metas.borrow_mut().shift_remove(id);
        fs::rm(&path::join(&[&self.input_dir, &format!("{id}.md")]), RmOptions::FORCE).await.unwrap();
        change(KnowledgeEntryChangeKind::Deleted, id)
    }
}
impl KnowledgeEntryMirror for FakeStore {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.metas.borrow().values().cloned().collect()
    }
    fn mykg_input_dir(&self) -> &str {
        &self.input_dir
    }
}
#[async_trait(?Send)]
impl KnowledgeStorePort for FakeStore {
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        self.metas.borrow().get(id).cloned()
    }
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>> {
        let body = self.bodies.borrow().get(id).cloned().unwrap_or_default();
        Ok(self.get_meta(id).map(|meta| KnowledgeEntry { meta: (*meta).clone(), body }))
    }
    async fn set_link_state(&self, ids: &[String], state: KnowledgeLinkState) -> Result<()> {
        if self.fail_states.get() {
            return Err(Error::new("disk full"));
        }
        for id in ids {
            self.link_states.borrow_mut().insert(id.clone(), state);
            if let Some(meta) = self.metas.borrow_mut().get_mut(id) {
                Rc::make_mut(meta).link_state = state;
            }
        }
        Ok(())
    }
    fn link_context(&self, id: &str) -> Option<i64> {
        self.context_of(id)
    }
    async fn set_link_context(&self, ids: &[String], version: i64) -> Result<()> {
        if self.fail_contexts {
            return Err(Error::new("disk full"));
        }
        for id in ids {
            if self.metas.borrow().contains_key(id) {
                self.link_contexts.borrow_mut().insert(id.clone(), version);
            }
        }
        Ok(())
    }
    fn on_change(&self, _: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription {
        Subscription::new(|| {})
    }
}
fn change(kind: KnowledgeEntryChangeKind, id: &str) -> KnowledgeEntryChange {
    KnowledgeEntryChange { kind, entry_ids: vec![id.to_owned()] }
}

#[derive(Default)]
struct FakeGraph {
    loads: RefCell<Vec<String>>,
    /// Each node's type, when it has one.
    nodes: RefCell<Vec<Option<String>>>,
    /// A load says it was reached, then waits.
    gate: RefCell<Option<(Deferred<()>, Promise<()>)>>,
}
impl FakeGraph {
    fn set(&self, types: &[(&str, usize)]) {
        self.nodes.replace(types.iter().flat_map(|(r#type, n)| vec![Some((*r#type).to_owned()); *n]).collect());
    }
}
#[async_trait(?Send)]
impl KnowledgeGraphPort for FakeGraph {
    async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals> {
        self.loads.borrow_mut().push(output_dir.to_owned());
        let gate = self.gate.take();
        if let Some((reached, read)) = gate {
            reached.resolve(());
            read.await;
        }
        let text = fs::read_file_to_string(&path::join(&[output_dir, "nodes.jsonl"])).await?;
        let nodes: Result<Vec<_>> =
            text.split('\n').filter(|line| !line.is_empty()).map(|line| Ok(json::parse(line)?["type"].as_str().map(str::to_owned))).collect();
        self.nodes.replace(nodes?);
        Ok(self.counts())
    }
    fn counts(&self) -> KnowledgeGraphTotals {
        KnowledgeGraphTotals { nodes: self.nodes.borrow().len() as i64, edges: 0 }
    }
    fn concept_types(&self) -> IndexMap<String, i64> {
        let mut types = IndexMap::new();
        for r#type in self.nodes.borrow().iter().flatten() {
            *types.entry(r#type.clone()).or_insert(0) += 1;
        }
        types
    }
}

struct FakeSettings {
    on: Cell<bool>,
    value: RefCell<KnowledgeSettings>,
    changed: Emitter<()>,
}
impl FakeSettings {
    fn set(&self, on: bool) {
        self.on.set(on);
        self.changed.emit(&());
    }
    fn concurrency(&self, chats: i64) {
        self.value.borrow_mut().concurrency = chats;
    }
}
impl KnowledgeSettingsPort for FakeSettings {
    fn enabled(&self) -> bool {
        self.on.get()
    }
    fn get(&self) -> KnowledgeSettings {
        self.value.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
}

struct FakeRuntime;
impl KnowledgeRuntimePort for FakeRuntime {
    fn current(&self) -> Option<KnowledgeRuntime> {
        Some(FAKE_RUNTIME.clone())
    }
    fn on_change(&self, _: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// A child the test drives: it prints the session line and exits when told.
struct FakeChild {
    args: Vec<String>,
    stdout: PassThrough,
    child: ChildProcess,
}
impl FakeChild {
    fn new(args: &[String]) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (this, stdout, stderr) = (this.clone(), PassThrough::new(), PassThrough::new());
            let child = ChildProcess::from_parts(ChildParts {
                pid: Some(4242),
                stdout: Some(stdout.clone().into()),
                stderr: Some(stderr.clone().into()),
                kill: Some(Rc::new(move |signal| {
                    if let Some(this) = this.upgrade() {
                        this.end(None, Some(signal));
                    }
                    stderr.end();
                    true
                })),
                ..Default::default()
            });
            Self { args: args.to_vec(), stdout, child }
        })
    }
    fn end(&self, code: Option<i64>, signal: Option<Signal>) {
        self.stdout.end();
        self.child.emit_close(code, signal);
    }
    fn exit(&self, code: i64) {
        self.end(Some(code), None);
    }
    fn session(&self, name: &str) {
        self.stdout.write(format!("Session: {name}\n"));
    }
}
/// The children started so far.
#[derive(Clone, Default)]
struct Children(Rc<RefCell<Vec<Rc<FakeChild>>>>);
impl Children {
    fn spawn(&self) -> SpawnMykg {
        let children = self.0.clone();
        Rc::new(move |_, args, _| {
            let child = FakeChild::new(args);
            children.borrow_mut().push(child.clone());
            Ok(child.child.clone())
        })
    }
    fn len(&self) -> usize {
        self.0.borrow().len()
    }
    fn at(&self, i: usize) -> Rc<FakeChild> {
        self.0.borrow()[i].clone()
    }
    /// Until `count` were started.
    async fn started(&self, h: &Harness, count: usize) {
        let children = self.clone();
        h.until(move |_| children.len() == count).await;
    }
}

/// The process probe's answers: no command line, a start time, no signal delivered.
struct NoProbe;
#[async_trait(?Send)]
impl MykgProcessProbe for NoProbe {
    async fn cmdline(&self, _: i64) -> Option<String> {
        None
    }
    async fn start_time(&self, _: i64) -> Option<i64> {
        Some(777)
    }
    fn signal(&self, _: i64, _: Signal) -> bool {
        false
    }
}

// Harness

type Extra = Box<dyn FnOnce(&mut KnowledgeLinkingOptions)>;
#[derive(Default)]
struct Setup {
    appdir: Option<Rc<TempDir>>,
    /// Empty: `a1` and `a2`.
    accounts: Vec<&'static str>,
    behaviour: Vec<(&'static str, FakeAccountBehaviour)>,
    manual: bool,
    /// `None`: the fake myKG under Node.
    spawn: Option<SpawnMykg>,
    clock: Option<Rc<FakeClock>>,
    store: Option<Rc<FakeStore>>,
    answer_for: Option<AnswerFor>,
    extra: Option<Extra>,
}

struct ServiceTools(Weak<KnowledgeLinkingService>);
impl ServiceTools {
    fn service(&self) -> Result<Rc<KnowledgeLinkingService>> {
        self.0.upgrade().ok_or_else(|| Error::new("the service is gone"))
    }
}
#[async_trait(?Send)]
impl FakeWorkerTools for ServiceTools {
    async fn next(&self, session_id: &str) -> Result<KnowledgeWorkerNextResponse> {
        self.service()?.worker_next(session_id, None, None).await
    }
    async fn submit(&self, session_id: &str, task_id: &str, answer: &str) -> Result<KnowledgeWorkerSubmitResponse> {
        self.service()?.worker_submit(session_id, task_id, answer, None).await
    }
}

#[derive(Clone)]
struct Harness {
    appdir: Rc<TempDir>,
    clock: Rc<FakeClock>,
    store: Rc<FakeStore>,
    graph: Rc<FakeGraph>,
    settings: Rc<FakeSettings>,
    port: Rc<FakeWorkerPort>,
    service: Rc<KnowledgeLinkingService>,
    mykg_dir: String,
}

fn temp_appdir() -> Rc<TempDir> {
    Rc::new(temp_dir("orq-linking-"))
}

fn harness(setup: Setup) -> Harness {
    let appdir = setup.appdir.unwrap_or_else(temp_appdir);
    let clock = setup.clock.unwrap_or_else(|| FakeClock::starting_at("2026-10-23T10:00:00.000Z"));
    let store = setup.store.unwrap_or_else(|| FakeStore::new(&appdir, false));
    let graph = Rc::new(FakeGraph::default());
    let value = KnowledgeSettings { concurrency: 2, ..Default::default() };
    let settings = Rc::new(FakeSettings { on: Cell::new(true), value: RefCell::new(value), changed: Emitter::new() });
    let accounts = if setup.accounts.is_empty() { vec!["a1", "a2"] } else { setup.accounts };
    let now = clock.clone();
    let port = FakeWorkerPort::new(
        accounts.into_iter().map(str::to_owned).collect(),
        Rc::new(move || now.now()),
        FakeWorkerPortOptions {
            behaviour: setup.behaviour.into_iter().map(|(id, behaviour)| (id.to_owned(), behaviour)).collect(),
            answer_for: setup.answer_for,
        },
    );
    port.mode.set(if setup.manual { FakeWorkerMode::Manual } else { FakeWorkerMode::Auto });
    let spawn = setup.spawn.unwrap_or_else(|| {
        let spawn = fake_spawn();
        Rc::new(move |file, args, options| {
            let child = spawn(file, args, options)?;
            STARTED.with(|started| started.children.borrow_mut().push(child.clone()));
            Ok(child)
        })
    });
    let mut options =
        KnowledgeLinkingOptions::new(appdir.path(), Rc::new(FakeRuntime), settings.clone(), store.clone(), graph.clone(), port.clone(), clock.clone());
    options.spawn = Some(spawn);
    options.process_probe = Some(Rc::new(NoProbe));
    if let Some(extra) = setup.extra {
        extra(&mut options);
    }
    let service = KnowledgeLinkingService::new(options);
    port.tools.replace(Some(Rc::new(ServiceTools(Rc::downgrade(&service)))));
    STARTED.with(|started| started.services.borrow_mut().push(service.clone()));
    let mykg_dir = knowledge_mykg_dir(appdir.path(), None);
    Harness { appdir, clock, store, graph, settings, port, service, mykg_dir }
}

impl Harness {
    /// Resolves once `predicate` holds, re-checked on every status event.
    async fn until(&self, predicate: impl Fn(&Harness) -> bool + 'static) {
        if predicate(self) {
            return;
        }
        let holds: Deferred<()> = Deferred::new();
        let (h, found) = (self.clone(), holds.clone());
        let checks = self.service.events.status.on(move |()| {
            if !found.is_settled() && predicate(&h) {
                found.resolve(());
            }
        });
        holds.promise().await;
        checks.off();
    }
    /// Until `runs` runs ended well.
    async fn ran_ok(&self, runs: usize) {
        self.until(move |h| h.recent().iter().filter(|run| run.outcome == KnowledgeRunOutcome::Ok).count() >= runs).await;
    }
    async fn ended(&self, outcome: KnowledgeRunOutcome) {
        self.until(move |h| h.last().is_some_and(|run| run.outcome == outcome)).await;
    }
    fn recent(&self) -> Vec<KnowledgeRunSummary> {
        self.service.snapshot().recent_runs
    }
    fn last(&self) -> Option<KnowledgeRunSummary> {
        self.service.snapshot().last_run
    }
    fn last_run(&self) -> KnowledgeRunSummary {
        self.last().unwrap()
    }
    fn last_error(&self) -> String {
        self.service.snapshot().last_error.map(|error| error.message).unwrap_or_default()
    }
    /// `KnowledgeStatus.relink` as `(pending, done, total)`.
    fn relink(&self) -> Option<(i64, i64, i64)> {
        self.service.snapshot().relink.unwrap().map(|relink| (relink.pending, relink.done, relink.total))
    }
    /// Each run's argv of the fake myKG.
    async fn argv(&self) -> Vec<Vec<String>> {
        let Ok(text) = fs::read_file_to_string(&self.mykg("fake-mykg.log")).await else { return Vec::new() };
        text.trim().split('\n').map(|line| json::from_value(json::parse(line).unwrap()["argv"].clone()).unwrap()).collect()
    }
    fn mykg(&self, name: &str) -> String {
        path::join(&[&self.mykg_dir, name])
    }
    /// What the fake myKG does next (`fake-mykg.json`).
    async fn steer(&self, control: Value) {
        fs::mkdir(&self.mykg_dir, MkdirOptions::RECURSIVE).await.unwrap();
        write_json(&self.mykg("fake-mykg.json"), &control).await;
    }
    async fn unsteer(&self) {
        fs::rm(&self.mykg("fake-mykg.json"), RmOptions::default()).await.unwrap();
    }
    /// `state.json` once every write asked for so far has landed (the service does not wait for the ones a finished run or round asks for).
    async fn state(&self) -> KnowledgeLinkingStateRecord {
        self.service.state_file.flush().await;
        self.on_disk().await
    }
    /// `state.json` as it is right now.
    async fn on_disk(&self) -> KnowledgeLinkingStateRecord {
        parse_knowledge_linking_state(&read_json(&self.state_path())).unwrap()
    }
    fn state_path(&self) -> String {
        knowledge_state_path(self.appdir.path(), None)
    }
    /// The entry is saved and linking is told.
    async fn save(&self, id: &str, body: &str) {
        let change = self.store.put(id, body).await;
        self.service.entries_changed(&change);
    }
    async fn save_all(&self, ids: &[String]) {
        for id in ids {
            self.save(id, &format!("body of {id}")).await;
        }
    }
    async fn debounce(&self) {
        self.clock.advance(20_000).await;
    }
    /// Every task input the chats were shown.
    fn inputs(&self) -> Vec<FakeWorkerInput> {
        self.port.sessions.borrow().iter().flat_map(|session| session.inputs.borrow().clone()).collect()
    }
    fn inputs_of(&self, step: &str) -> Vec<FakeWorkerInput> {
        self.inputs().into_iter().filter(|input| input.step == step).collect()
    }
    fn with_context(&self) -> usize {
        self.inputs_of("pass2").iter().filter(|input| input.input.contains(CONTEXT_HEADING)).count()
    }
    /// The pair-check rounds with chats in the list.
    fn rounds(&self) -> usize {
        let workers = self.service.snapshot().workers;
        workers.iter().filter(|worker| worker.run_id.starts_with("kp_")).map(|worker| &*worker.run_id).collect::<IndexSet<_>>().len()
    }
    /// Resolves once `holds`, checked at every pair-check change from now on.
    fn checked(&self, holds: impl Fn(&KnowledgePairChecks) -> bool + 'static) -> Promise<()> {
        let done: Deferred<()> = Deferred::new();
        let (checks, found) = (self.service.pair_checks.clone(), done.clone());
        self.service.pair_checks.on_change(Rc::new(move || {
            if holds(&checks) {
                found.resolve(());
            }
        }));
        done.promise()
    }
}

async fn write_json(path: &str, value: &Value) {
    fs::write_file(path, json::stringify(value)).await.unwrap();
}
async fn lines_of(file: &str) -> Vec<Value> {
    fs::read_file_to_string(file).await.unwrap().trim().split('\n').map(|line| json::parse(line).unwrap()).collect()
}

fn id(n: usize) -> String {
    format!("ke_{n:012}")
}
fn ids(count: usize) -> Vec<String> {
    (1..=count).map(id).collect()
}
fn queued(pending_entries: i64, starts_at: &str) -> KnowledgeLinkingState {
    KnowledgeLinkingState::Queued { pending_entries, starts_at: starts_at.into(), behind: None }
}
fn is_queued(state: &KnowledgeLinkingState) -> bool {
    matches!(state, KnowledgeLinkingState::Queued { .. })
}
fn is_running(state: &KnowledgeLinkingState) -> bool {
    matches!(state, KnowledgeLinkingState::Running { .. })
}
/// `(reason, message, resumes_at)` of a pause.
fn paused(state: &KnowledgeLinkingState) -> Option<(KnowledgePauseReason, String, Option<String>)> {
    match state {
        KnowledgeLinkingState::Paused { reason, message, resumes_at, .. } => Some((*reason, message.clone(), resumes_at.clone())),
        _ => None,
    }
}
fn paused_for(state: &KnowledgeLinkingState, reason: KnowledgePauseReason) -> bool {
    paused(state).is_some_and(|pause| pause.0 == reason)
}
fn extract_args(appdir: &TempDir, rest: &[&str]) -> Vec<String> {
    let input = knowledge_mykg_input_dir(appdir.path(), None);
    ["extract-graph", &input].iter().chain(rest).map(|arg| (*arg).to_owned()).collect()
}
fn count(tokens_in: i64, out: i64) -> KnowledgeTokenCount {
    KnowledgeTokenCount { r#in: tokens_in, out }
}
/// An account that hits its limit after one answer.
fn limited(resets_at: &str) -> FakeAccountBehaviour {
    FakeAccountBehaviour { limit_after: Some(1), resets_at: Some(resets_at.into()), invalid_first: false }
}
const LINKED: Option<KnowledgeLinkState> = Some(KnowledgeLinkState::Linked);
const FAILED: Option<KnowledgeLinkState> = Some(KnowledgeLinkState::Failed);
const RESETS: &str = "2026-10-23T15:00:00.000Z";
/// The session a child of the first run (started at 10:00:20) names.
const SESSION: &str = "2026-10-23T10-00-20";
const OLD_SESSION: &str = "2026-10-23T09-00-00";

/// A run in flight, as recorded.
fn recorded_run(id_: &str, mode: KnowledgeRunRecordMode) -> KnowledgeCurrentRunRecord {
    KnowledgeCurrentRunRecord {
        id: id_.into(),
        mode,
        started_at: "2026-10-23T09:30:00.000Z".into(),
        session: Some(OLD_SESSION.into()),
        entry_ids: vec![id(1)],
        entry_hashes: IndexMap::new(),
        tasks: 0,
        tokens_in: 0,
        tokens_out: 0,
        pid: None,
        pid_start_time: None,
        relink_entry_ids: None,
        context_entry_ids: None,
        extra: Map::new(),
    }
}
async fn write_state(appdir: &TempDir, state: &KnowledgeLinkingStateRecord) {
    write_in(&knowledge_state_path(appdir.path(), None), &serialize_knowledge_linking_state(state, None));
}

// The coalesced queue

/// a save made while start() still loads the state reports queued, and is linked once loading finishes
#[rt::test]
async fn a_save_made_while_the_state_loads_is_queued_and_linked() {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), ..Default::default() });
    let saved = h.store.put(&id(1), "one").await;
    let service = h.service.clone();
    let starting = rt::spawn(async move { service.start().await });
    // state.json is still being read: the change is buffered, and the status says it is waiting.
    h.service.entries_changed(&saved);
    h.service.entries_changed(&change(KnowledgeEntryChangeKind::Edited, &id(1)));
    assert_eq!(h.service.status(), queued(1, "2026-10-23T10:00:00.000Z"));
    starting.await.unwrap();
    assert_eq!(h.service.status(), queued(1, "2026-10-23T10:00:20.000Z"));
    h.debounce().await;
    children.started(&h, 1).await;
    assert_eq!(h.state().await.current_run.unwrap().entry_ids, [id(1)], "the run links it");
    stop_all().await;
}

/// entries saved while linking could not start are queued by the next start, those already linked are not
#[rt::test]
async fn entries_saved_while_linking_could_not_start_are_queued_by_the_next_start() {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), ..Default::default() });
    for n in 1..=2 {
        h.store.put(&id(n), &n.to_string()).await;
    }
    h.store.set_link_state(&[id(1)], KnowledgeLinkState::Linked).await.unwrap();
    h.service.start().await.unwrap();
    let KnowledgeLinkingState::Queued { pending_entries, starts_at, .. } = h.service.status() else { panic!("not queued") };
    assert_eq!((pending_entries, starts_at.as_str()), (1, "2026-10-23T10:00:20.000Z"));
    assert_eq!(h.state().await.pending_entry_ids, [id(2)]);
    h.debounce().await;
    children.started(&h, 1).await;
    stop_all().await;
}

/// starts 20 s after the last change, never later than 2 min after the first; relabels never queue
#[rt::test]
async fn a_run_starts_after_the_debounce_and_never_later_than_two_minutes() {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), ..Default::default() });
    h.service.start().await.unwrap();
    h.service.entries_changed(&change(KnowledgeEntryChangeKind::Relabelled, &id(1)));
    assert_eq!(h.service.status(), KnowledgeLinkingState::Idle);

    h.save(&id(1), "one").await;
    assert_eq!(h.service.status(), queued(1, "2026-10-23T10:00:20.000Z"));
    // A change every 15 s keeps pushing the start back…
    for i in 2..=8 {
        h.clock.advance(15_000).await;
        assert_eq!(children.len(), 0, "no run yet at {i}");
        h.save(&id(i), &i.to_string()).await;
    }
    // …until the 2-minute cap after the first pending change (10:02:00).
    assert_eq!(h.service.status(), queued(8, "2026-10-23T10:02:00.000Z"));
    h.clock.advance(14_999).await;
    assert_eq!(children.len(), 0);
    h.clock.advance(1).await;
    children.started(&h, 1).await;
    assert_eq!(children.at(0).args, extract_args(&h.appdir, &[]), "the first run is a full extract");
    let state = h.on_disk().await;
    assert_eq!(state.current_run.unwrap().entry_ids.len(), 8, "the run is persisted with its entries before the child runs");
    assert!(state.pending_entry_ids.is_empty());

    // Saves during the run queue the next one.
    h.save(&id(9), "nine").await;
    assert!(matches!(h.service.status(), KnowledgeLinkingState::Running { pending_entries: 1, .. }));
    let session = "2026-10-23T10-02-00";
    children.at(0).session(session);
    h.until(|h| h.last().is_some_and(|run| !run.id.is_empty()) && is_running(&h.service.status())).await;
    let paths = mykg_session_paths(&h.mykg_dir, session);
    write_in(&paths.nodes, "{\"id\":\"a\"}\n");
    children.at(0).exit(0);
    h.ran_ok(1).await;
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    assert_eq!(*h.graph.loads.borrow(), [paths.output]);
    // The queued change starts its own run once its debounce passes (it was saved during the run).
    h.until(|h| is_queued(&h.service.status())).await;
    h.debounce().await;
    children.started(&h, 2).await;
    assert_eq!(children.at(1).args, extract_args(&h.appdir, &["--session", session, "--update"]));
    children.at(1).exit(1);
    h.service.idle().await;
    stop_all().await;
}

// One child per run

/// two environment changes in a row resume an interrupted run once, and a stopped service starts none
#[rt::test]
async fn an_interrupted_run_is_resumed_once_and_a_stopped_service_starts_none() {
    let children = Children::default();
    let first = harness(Setup { spawn: Some(children.spawn()), manual: true, ..Default::default() });
    first.service.start().await.unwrap();
    first.save(&id(1), "one").await;
    first.debounce().await;
    children.started(&first, 1).await;
    first.service.stop().await;
    assert!(first.on_disk().await.current_run.is_some(), "the interrupted run stays recorded");

    let again = || harness(Setup {
        appdir: Some(first.appdir.clone()),
        store: Some(first.store.clone()),
        spawn: Some(children.spawn()),
        manual: true,
        ..Default::default()
    });
    let second = again();
    second.settings.on.set(false);
    second.service.start().await.unwrap();
    assert_eq!(children.len(), 1);
    // The plugin comes on and, at once, another setting moves: both ask to resume the run.
    second.settings.set(true);
    second.settings.set(true);
    second.until(|h| is_running(&h.service.status())).await;
    flush_async_rounds(20).await;
    assert_eq!(children.len(), 2, "one myKG child for the resumed run, never two on its session");

    // Stopping while a start is under way never leaves a child behind.
    second.service.stop().await;
    let third = again();
    let service = third.service.clone();
    let starting = rt::spawn(async move { service.start().await });
    third.service.stop().await;
    starting.await.unwrap();
    flush_async_rounds(20).await;
    assert_eq!(children.len(), 2, "no child after stop()");
    stop_all().await;
}

// An interrupted schema-growth run

/// grows the schema again only until an attempt grew it, then goes on as an update that redoes an unfinished back-fill
#[rt::test]
async fn an_interrupted_schema_growth_grows_the_schema_once() {
    let appdir = temp_appdir();
    let paths = mykg_session_paths(&knowledge_mykg_dir(appdir.path(), None), OLD_SESSION);
    fs::mkdir(&paths.intermediate, MkdirOptions::RECURSIVE).await.unwrap();
    let mut state = empty_knowledge_linking_state();
    state.session = Some(OLD_SESSION.into());
    state.current_run = Some(recorded_run("kr_grow", KnowledgeRunRecordMode::GrowSchema));
    write_state(&appdir, &state).await;
    let pipeline = async |flattened_at: &str| {
        let done = json!({ "status": "done", "completed_at": flattened_at });
        let steps = json!({ "pass1": done, "schema_flatten": done, "pass2": { "status": "running" } });
        write_json(&path::join(&[&paths.intermediate, "pipeline_state.json"]), &json!({ "status": "running", "steps": steps })).await;
    };
    let children = Children::default();
    let service = |store: Option<Rc<FakeStore>>| {
        harness(Setup { appdir: Some(appdir.clone()), store, spawn: Some(children.spawn()), manual: true, ..Default::default() })
    };
    let update_args = extract_args(&appdir, &["--session", OLD_SESSION, "--update"]);
    let grow_args = extract_args(&appdir, &["--session", OLD_SESSION, "--update", "--append-with-grow-schema"]);

    // Its schema last grew before the run started (an earlier run's): this run still grows it.
    pipeline("2026-10-23T09:00:00.000000+00:00").await;
    let first = service(None);
    first.service.start().await.unwrap();
    children.started(&first, 1).await;
    assert_eq!(children.at(0).args, grow_args);
    first.service.stop().await;

    // An attempt of this run grew it (myKG's microsecond timestamp) and was stopped while it back-filled two old entries: the next one does not grow it again,
    // and re-extracts those two.
    pipeline("2026-10-23T09:45:00.123456+00:00").await;
    let manifest = path::join(&[&paths.intermediate, "file_manifest.json"]);
    let committed = path::join(&[&paths.root, "orquester-committed-manifest.json"]);
    let files = json!({ "ke_old000000001.md": {}, "ke_old000000002.md": {}, "ke_old000000003.md": {} });
    write_json(&manifest, &files).await;
    write_json(&committed, &files).await;
    let log = async |lines: &[&str]| fs::write_file(&path::join(&[&paths.root, "run.log"]), format!("{}\n", lines.join("\n"))).await.unwrap();
    log(&[
        &format!("09:44:00 [INFO] mykg.cli — Command: /venv/bin/mykg {}", grow_args.join(" ")),
        "09:45:00 [INFO] mykg.orchestrator — DONE schema_flatten",
        "09:45:00 [INFO] mykg.steps.pass2 — Step 6 — grow_schema back-fill: re-extracting 2 old file(s), chunks {'ke_old000000001.md': [1], 'ke_old000000002.md': [1, 2]}",
        "09:45:30 [INFO] mykg.pass2 — Pass 2 progress — 1/2 files, 1/3 chunks (33.3%) — elapsed 0m 30s — ETA ~0h 01m",
    ])
    .await;
    let second = service(Some(first.store.clone()));
    second.service.start().await.unwrap();
    children.started(&second, 2).await;
    assert_eq!(children.at(1).args, update_args);
    let run = second.state().await.current_run.unwrap();
    assert_eq!(run.mode, KnowledgeRunRecordMode::GrowSchema, "still recorded as the schema-growth run it is");
    for file in [&manifest, &committed] {
        let left = read_json(file);
        assert_eq!(json::keys(left.as_object().unwrap()), ["ke_old000000003.md"], "the unfinished back-fill's entries are extracted again");
    }
    second.service.stop().await;

    // That run failed; the next one, a new schema-growth run, does not grow the schema again either: it grew after the last run that succeeded.
    let run = |id: &str, mode, started_at: &str, finished_at: &str, outcome, error: Option<&str>| KnowledgeRunRecord {
        id: id.into(),
        mode,
        started_at: started_at.into(),
        finished_at: Some(finished_at.into()),
        duration_ms: Some(1.0),
        entries: 1,
        tasks: 1,
        tokens_in: 0,
        tokens_out: 0,
        outcome,
        error: error.map(str::to_owned),
        extra: Map::new(),
    };
    let mut next = empty_knowledge_linking_state();
    next.session = Some(OLD_SESSION.into());
    next.recent_runs = vec![
        run(
            "kr_grow",
            KnowledgeRunRecordMode::GrowSchema,
            "2026-10-23T09:30:00.000Z",
            "2026-10-23T09:50:00.000Z",
            KnowledgeRunRecordOutcome::Failed,
            Some("x"),
        ),
        run("kr_good", KnowledgeRunRecordMode::Update, "2026-10-23T08:50:00.000Z", "2026-10-23T09:00:00.000Z", KnowledgeRunRecordOutcome::Ok, None),
    ];
    let after = recorded_run("kr_after", KnowledgeRunRecordMode::GrowSchema);
    next.current_run = Some(KnowledgeCurrentRunRecord { started_at: "2026-10-23T10:00:00.000Z".into(), ..after });
    write_state(&appdir, &next).await;
    log(&[&format!("09:46:00 [INFO] mykg.cli — Command: /venv/bin/mykg {}", update_args.join(" "))]).await;
    let third = service(Some(first.store.clone()));
    third.service.start().await.unwrap();
    children.started(&third, 3).await;
    assert_eq!(children.at(2).args, update_args);
    stop_all().await;
}

// A Pass 2 answer myKG would fail its batch on

/// is refused and redone by the chat, so the entry is linked
#[rt::test]
async fn a_pass_2_answer_mykg_would_fail_on_is_refused_and_redone() {
    let answered = Rc::new(Cell::new(0));
    let tries = answered.clone();
    let answer_for: AnswerFor = Rc::new(move |task| {
        let answer = default_answer(task);
        if task.step != "pass2" {
            return answer;
        }
        let mut value = json::parse(&answer).unwrap();
        let node = value["nodes"][0]["id"].clone();
        // The first try leaves an edge without "to" (myKG reads edge["to"] unchecked and fails the batch).
        let mut edge = json!({ "id": "edge-1", "type": "related_to", "from": node });
        if tries.get() > 0 {
            edge["to"] = node;
        }
        value["edges"] = json!([edge]);
        tries.set(tries.get() + 1);
        json::stringify(&value)
    });
    let h = harness(Setup { answer_for: Some(answer_for), ..Default::default() });
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(answered.get(), 2, "asked once more after the refusal");
    assert_eq!(h.port.sessions.borrow().iter().map(|session| session.refused.get()).sum::<i64>(), 1);
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    stop_all().await;
}

// Concurrency raised while a run links

/// relaunches the child as a resume of the same run when it needs more calls in flight, and leaves it be for fewer
#[rt::test]
async fn more_chats_relaunch_the_child_and_fewer_do_not() {
    let appdir = temp_appdir();
    let paths = mykg_session_paths(&knowledge_mykg_dir(appdir.path(), None), OLD_SESSION);
    fs::mkdir(&paths.intermediate, MkdirOptions::RECURSIVE).await.unwrap();
    let mut state = empty_knowledge_linking_state();
    state.session = Some(OLD_SESSION.into());
    state.current_run = Some(recorded_run("kr_more", KnowledgeRunRecordMode::Update));
    write_state(&appdir, &state).await;
    let children = Children::default();
    let h = harness(Setup { appdir: Some(appdir), spawn: Some(children.spawn()), manual: true, ..Default::default() });
    h.settings.concurrency(1);
    let in_flight = async || {
        let config = fs::read_file_to_string(&h.mykg("mykg_config.yaml")).await.unwrap();
        re!(r"pass2:\n(?:\s+\w+: .*\n)*?\s+max_workers: (\d+)").exec(&config).unwrap().str(1).to_owned()
    };
    h.service.start().await.unwrap();
    children.started(&h, 1).await;
    assert_eq!(in_flight().await, "4");

    h.settings.concurrency(5);
    h.settings.set(true);
    children.started(&h, 2).await;
    assert_eq!(children.at(0).child.signal_code(), Some(SIGTERM), "the child read the old config");
    assert_eq!(in_flight().await, "15");
    assert_eq!(h.state().await.current_run.unwrap().id, "kr_more", "the same run, resumed");
    assert_eq!(children.at(1).args, children.at(0).args);

    h.settings.concurrency(2);
    h.settings.set(true);
    flush_async_rounds(20).await;
    assert_eq!(children.len(), 2, "fewer chats need no relaunch");
    stop_all().await;
}

// A myKG child left running by the previous daemon

/// The process table with the child 4242 of `appdir` in it, while `alive`.
struct ChildProbe {
    appdir: Rc<TempDir>,
    alive: Rc<Cell<bool>>,
    on_signal: Rc<dyn Fn(Signal)>,
}
#[async_trait(?Send)]
impl MykgProcessProbe for ChildProbe {
    async fn cmdline(&self, pid: i64) -> Option<String> {
        let input = knowledge_mykg_input_dir(self.appdir.path(), None);
        (pid == 4242 && self.alive.get()).then(|| format!("/venv/bin/python /venv/bin/mykg extract-graph {input} --session s"))
    }
    async fn start_time(&self, pid: i64) -> Option<i64> {
        (pid == 4242 && self.alive.get()).then_some(777)
    }
    fn signal(&self, _: i64, signal: Signal) -> bool {
        (self.on_signal)(signal);
        true
    }
}
fn with_probe(probe: ChildProbe) -> Option<Extra> {
    Some(Box::new(move |options| options.process_probe = Some(Rc::new(probe))))
}
fn alive() -> Rc<Cell<bool>> {
    Rc::new(Cell::new(true))
}

/// is stopped (SIGTERM, SIGKILL after the grace) and gone before the resumed run starts its own child
#[rt::test]
async fn a_surviving_child_is_gone_before_the_resumed_run_starts_its_own() {
    let events: Rc<RefCell<Vec<String>>> = Rc::default();
    let children = Children::default();
    let spawn: SpawnMykg = {
        let (events, spawn) = (events.clone(), children.spawn());
        Rc::new(move |file, args, options| {
            events.borrow_mut().push("spawn".into());
            spawn(file, args, options)
        })
    };
    let appdir = temp_appdir();
    let first = harness(Setup {
        appdir: Some(appdir.clone()),
        spawn: Some(spawn.clone()),
        manual: true,
        extra: with_probe(ChildProbe { appdir: appdir.clone(), alive: alive(), on_signal: Rc::new(|_| {}) }),
        ..Default::default()
    });
    first.service.start().await.unwrap();
    first.save(&id(1), "one").await;
    first.debounce().await;
    children.started(&first, 1).await;
    first.service.stop().await;
    let recorded = first.on_disk().await.current_run.unwrap();
    assert_eq!(recorded.pid, Some(4242));
    assert_eq!(recorded.pid_start_time, Some(777), "the child's start time is recorded with its pid");

    // The daemon died without stopping its child: it is still running, and ignores SIGTERM.
    let survivor = alive();
    let term_sent: Deferred<()> = Deferred::new();
    let on_signal = {
        let (events, survivor, term_sent) = (events.clone(), survivor.clone(), term_sent.clone());
        move |signal: Signal| {
            events.borrow_mut().push(signal.to_string());
            if signal == SIGTERM {
                term_sent.resolve(());
            }
            if signal == SIGKILL {
                survivor.set(false);
            }
        }
    };
    let second = harness(Setup {
        appdir: Some(appdir.clone()),
        store: Some(first.store.clone()),
        spawn: Some(spawn),
        manual: true,
        extra: with_probe(ChildProbe { appdir: appdir.clone(), alive: survivor, on_signal: Rc::new(on_signal) }),
        ..Default::default()
    });
    let service = second.service.clone();
    let starting = rt::spawn(async move { service.start().await.unwrap() });
    // State loading uses real I/O: measure the grace after SIGTERM, not after calling start().
    rt::promise::race([term_sent.promise(), starting.clone()]).await;
    second.clock.advance(9_000).await;
    assert_eq!(*events.borrow(), ["spawn", "SIGTERM"], "no new child while the old one may still write to the session");
    assert!(!starting.is_settled());
    second.clock.advance(1_000).await;
    starting.await;
    assert_eq!(*events.borrow(), ["spawn", "SIGTERM", "SIGKILL", "spawn"]);
    stop_all().await;
}

/// a survivor that cannot be stopped pauses the run with an error instead of starting a second child
#[rt::test]
async fn a_survivor_that_cannot_be_stopped_pauses_the_run() {
    let children = Children::default();
    let first = harness(Setup { spawn: Some(children.spawn()), manual: true, ..Default::default() });
    first.service.start().await.unwrap();
    first.save(&id(1), "one").await;
    first.debounce().await;
    children.started(&first, 1).await;
    first.service.stop().await;
    let second = harness(Setup {
        appdir: Some(first.appdir.clone()),
        store: Some(first.store.clone()),
        spawn: Some(children.spawn()),
        manual: true,
        extra: with_probe(ChildProbe { appdir: first.appdir.clone(), alive: alive(), on_signal: Rc::new(|_| {}) }),
        ..Default::default()
    });
    let service = second.service.clone();
    let starting = rt::spawn(async move { service.start().await.unwrap() });
    // The service waits on its clock (SIGTERM's grace, then SIGKILL's): time moves until it gives up.
    while !starting.is_settled() {
        second.clock.advance(1_000).await;
    }
    assert_eq!(children.len(), 1);
    assert!(paused_for(&second.service.status(), KnowledgePauseReason::Error));
    assert!(second.last_error().contains("did not stop"));
    assert!(second.state().await.current_run.is_some(), "the run stays recorded for the retry");
    stop_all().await;
}

// Tasks a previous myKG process left in the inbox

const SETTLE_MS: i64 = 120_000;
/// A fake clock that says when the run's settle timer is set.
struct SettleClock {
    clock: Rc<FakeClock>,
    settling: Rc<RefCell<Option<Deferred<()>>>>,
}
impl Clock for SettleClock {
    fn now(&self) -> Date {
        self.clock.now()
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        let timer = self.clock.set_timeout(f, ms);
        let settling = self.settling.borrow().clone();
        if let Some(settling) = settling.filter(|_| ms == SETTLE_MS) {
            settling.resolve(());
        }
        timer
    }
}

/// a re-run hands workers only the tasks its own process asks for; answered tasks stay cached
#[rt::test]
async fn a_re_run_hands_out_only_its_own_process_tasks() {
    let children = Children::default();
    let clock = FakeClock::starting_at("2026-10-23T10:00:00.000Z");
    let settling: Rc<RefCell<Option<Deferred<()>>>> = Rc::default();
    let settle_clock = Rc::new(SettleClock { clock: clock.clone(), settling: settling.clone() });
    let h = harness(Setup {
        clock: Some(clock),
        manual: true,
        spawn: Some(children.spawn()),
        extra: Some(Box::new(move |options| options.clock = settle_clock)),
        ..Default::default()
    });
    let fail_run = async |child: Rc<FakeChild>| {
        let started: Deferred<()> = Deferred::new();
        settling.replace(Some(started.clone()));
        child.exit(1);
        let service = h.service.clone();
        let drained = rt::spawn(async move { service.idle().await });
        // The child's close handler reads progress from disk before it asks the workers to settle. Advance only once that timer exists, or the run has already
        // drained without workers; filesystem latency cannot move it past a fixed clock jump and leave idle() waiting on frozen time.
        rt::promise::race([started.promise(), drained.clone()]).await;
        settling.replace(None);
        h.clock.advance(SETTLE_MS).await;
        drained.await;
    };
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    children.started(&h, 1).await;
    children.at(0).session(SESSION);
    let paths = mykg_session_paths(&h.mykg_dir, SESSION);
    let inbox = path::join(&[&paths.intermediate, "agent_inbox"]);
    let outbox = path::join(&[&paths.intermediate, "agent_outbox"]);
    h.ended(KnowledgeRunOutcome::Running).await;
    fs::mkdir(&inbox, MkdirOptions::RECURSIVE).await.unwrap();
    fs::mkdir(&outbox, MkdirOptions::RECURSIVE).await.unwrap();
    // The first process asked for two tasks; one was answered, then it died.
    let task = |system, user, step, context, created_at| MykgTaskInput { system, user, step, context, created_at };
    let answered = write_mykg_task(&inbox, task("PASS1", "corpus", "pass1", "pass1 batch 0/1", "2026-10-23T10:00:21.000Z")).await.unwrap();
    write_json(&path::join(&[&outbox, &format!("{answered}.answer.json")]), &json!({ "task_id": answered, "answer": "{}" })).await;
    fs::write_file(&path::join(&[&outbox, &format!("{answered}.done")]), "").await.unwrap();
    let leftover = write_mykg_task(&inbox, task("PASS2", "FILE old.md", "pass2", "pass2 batch 1", "2026-10-23T10:00:22.000Z")).await.unwrap();
    // The run waits for its chats to end their turns (they never do here), then records the failure.
    fail_run(children.at(0)).await;
    assert_eq!(h.last_run().outcome, KnowledgeRunOutcome::Failed);

    // The retry resumes the session with a new process.
    h.clock.advance(30 * 60_000).await;
    children.started(&h, 2).await;
    h.until(|h| is_running(&h.service.status())).await;
    let args = children.at(1).args.clone();
    assert_eq!(args[args.len() - 2..], ["--session", SESSION]);
    assert_eq!(fs::readdir(&inbox).await.unwrap(), [format!("{answered}.task.json")], "the previous process's unanswered task is gone");
    let mut kept = fs::readdir(&outbox).await.unwrap();
    kept.sort();
    assert_eq!(kept, [format!("{answered}.answer.json"), format!("{answered}.done")], "answers are kept for myKG's cache");
    // The live process asks for its own task (created later than the leftover was).
    let live = write_mykg_task(&inbox, task("PASS2", "FILE ke_000000000001.md", "pass2", "pass2 batch 1", "2026-10-23T10:32:00.000Z")).await.unwrap();
    let reply = h.service.worker_next("probe-worker", None, None).await.unwrap();
    assert!(matches!(&reply, KnowledgeWorkerNextResponse::Task { task } if task.task_id == live), "{reply:?}");
    assert_ne!(live, leftover);
    // A later part reads the held task again; a task the chat does not hold is a KNOWLEDGE_INVALID refusal.
    assert_eq!(h.service.worker_next("probe-worker", None, Some(&live)).await.unwrap(), reply);
    let error = h.service.worker_next("probe-worker", None, Some(&leftover)).await.unwrap_err();
    let refusal = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(refusal.code, KnowledgeErrorCode::Invalid);
    assert!(refusal.message.contains(&format!("Your task is {live}")), "{}", refusal.message);
    fail_run(children.at(1)).await;
    stop_all().await;
}

// The rebuild estimate

/// counts one name-normalization call per concept type of the current graph that has names to merge
#[rt::test]
async fn the_rebuild_estimate_counts_the_types_with_names_to_merge() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    let estimate = |entries, tasks| KnowledgeRebuildEstimate { entries, tasks };
    assert_eq!(h.service.rebuild_estimate().await.unwrap(), estimate(0, 0));
    for i in 1..=100 {
        h.store.put(&id(i), &"x".repeat(400)).await;
    }
    // Pass 1: one 16k batch + harmonize + review = 3; Pass 2: one call per entry = 100.
    h.graph.set(&[("Person", 30), ("Organization", 12), ("Tool", 2), ("Metric", 1)]);
    assert_eq!(h.service.rebuild_estimate().await.unwrap(), estimate(100, 3 + 100 + 3), "a type with a single name is never sent");
    h.graph.set(&[]);
    assert_eq!(h.service.rebuild_estimate().await.unwrap(), estimate(100, 3 + 100 + DEFAULT_NORMALIZE_TYPES), "no graph yet: the default number of types");
    stop_all().await;
}

// Link states

/// Entries 1 and 2 are in a run whose child waits to be told; `edit` changes entry 1 meanwhile, then the child ends well.
async fn edited_mid_run(edit: impl AsyncFnOnce(&Harness)) -> Harness {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), ..Default::default() });
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.save(&id(2), "two").await;
    h.debounce().await;
    children.started(&h, 1).await;
    edit(&h).await;
    children.at(0).session(SESSION);
    write_in(&mykg_session_paths(&h.mykg_dir, SESSION).nodes, "");
    h.ended(KnowledgeRunOutcome::Running).await;
    children.at(0).exit(0);
    h.ran_ok(1).await;
    h
}

/// an entry edited while its run is in flight stays pending and goes in the next run
#[rt::test]
async fn an_entry_edited_mid_run_stays_pending() {
    let h = edited_mid_run(async |h| h.save(&id(1), "one, edited mid-run").await).await;
    assert_eq!(h.store.link_state(&id(2)), LINKED);
    assert_eq!(h.store.link_state(&id(1)), None, "never marked linked from a stale extraction");
    assert_eq!(h.state().await.pending_entry_ids, [id(1)]);
    assert!(is_queued(&h.service.status()));
    stop_all().await;
}

/// an entry whose title or author is edited mid-run (its body hash unchanged) stays pending too
#[rt::test]
async fn an_entry_whose_metadata_is_edited_mid_run_stays_pending() {
    // The store's `edited` for a title change: the mirror moved, the body's contentHash did not.
    let h = edited_mid_run(async |h| h.service.entries_changed(&change(KnowledgeEntryChangeKind::Edited, &id(1)))).await;
    assert_eq!(h.store.link_state(&id(2)), LINKED);
    assert_eq!(h.store.link_state(&id(1)), None, "its new header line is not in the graph yet");
    assert_eq!(h.state().await.pending_entry_ids, [id(1)]);
    stop_all().await;
}

// Runs against a fake myKG and fake worker chats

/// links new entries through worker chats, then re-links only an edited one with --update
#[rt::test]
async fn new_entries_are_linked_and_an_edited_one_is_updated() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    for i in 1..=3 {
        h.save(&id(i), &format!("Author: A\nentry {i}")).await;
    }
    h.debounce().await;
    h.ran_ok(1).await;
    let first = h.last_run();
    assert_eq!(first.mode, KnowledgeRunMode::Full);
    assert_eq!(first.tasks, 4, "one Pass 1 call and one Pass 2 call per entry");
    assert_eq!(first.entries, 3);
    assert!(first.tokens_in > 0 && first.tokens_out > 0, "tokens from the chats' turns");
    for i in 1..=3 {
        assert_eq!(h.store.link_state(&id(i)), LINKED);
    }
    let state = h.state().await;
    let session = state.session.expect("the session myKG named is recorded");
    assert_eq!(state.current_run, None);
    assert_eq!(*h.graph.loads.borrow().last().unwrap(), mykg_session_paths(&h.mykg_dir, &session).output);
    // Instructions once per chat: the first Pass 2 task of a chat carries them, later ones point back.
    let mut pointed_back = 0;
    for session in h.port.sessions.borrow().iter() {
        let seen = session.seen_instructions.borrow();
        let pass2 = seen.iter().filter(|seen| seen.as_deref() == Some("PASS2-SYSTEM")).count();
        assert!(pass2 <= 1, "chat {} got the Pass 2 instructions at most once: {seen:?}", session.id);
        pointed_back += seen.iter().filter(|seen| seen.is_none()).count();
    }
    assert!(pointed_back >= 1);

    h.save(&id(2), "Author: A\nentry 2, edited").await;
    h.debounce().await;
    h.ran_ok(2).await;
    let second = h.last_run();
    assert_eq!(second.mode, KnowledgeRunMode::Update);
    assert_eq!(second.tasks, 1, "only the edited entry is extracted again");
    assert_eq!(h.argv().await[1], extract_args(&h.appdir, &["--session", &session, "--update"]));
    assert_eq!(h.service.status(), KnowledgeLinkingState::Idle);
    stop_all().await;
}

/// pauses with resumesAt when every account is limited, survives a restart, and resumes the same run
#[rt::test]
async fn a_run_paused_by_the_limits_survives_a_restart() {
    let first = harness(Setup { accounts: vec!["a1"], behaviour: vec![("a1", limited(RESETS))], ..Default::default() });
    first.settings.concurrency(1);
    first.service.start().await.unwrap();
    for i in 1..=2 {
        first.save(&id(i), &format!("entry {i}")).await;
    }
    first.debounce().await;
    first.until(|h| paused(&h.service.status()).is_some()).await;
    assert_eq!(
        first.service.status(),
        KnowledgeLinkingState::Paused {
            reason: KnowledgePauseReason::UsageLimit,
            message: "Every account is at its limit.".into(),
            resumes_at: Some(RESETS.into()),
            pending_entries: 0
        }
    );
    let run_id = first.state().await.current_run.unwrap().id;
    // The daemon stops mid-run: the child goes, the run stays recorded.
    first.service.stop().await;
    let persisted = first.on_disk().await.current_run.unwrap();
    assert_eq!(persisted.id, run_id);
    let session = persisted.session.expect("the session the run created is known");

    let second =
        harness(Setup { appdir: Some(first.appdir.clone()), store: Some(first.store.clone()), accounts: vec!["b1"], ..Default::default() });
    second.service.start().await.unwrap();
    second.ran_ok(1).await;
    let run = second.last_run();
    assert_eq!(run.id, run_id, "the interrupted run is re-run under its id");
    assert_eq!(run.outcome, KnowledgeRunOutcome::Ok);
    assert_eq!(*second.argv().await.last().unwrap(), extract_args(&first.appdir, &["--session", &session]));
    let answered: usize = second.port.sessions.borrow().iter().map(|session| session.answered.borrow().len()).sum();
    assert_eq!(answered, 2, "the task answered before the restart is not asked again");
    stop_all().await;
}

/// an update that fails after myKG deleted the graph puts the last good graph back, and a restart loads it
#[rt::test]
async fn a_failed_update_puts_the_last_good_graph_back() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.ran_ok(1).await;
    let output = mykg_session_paths(&h.mykg_dir, &h.state().await.session.unwrap()).output;
    let nodes = path::join(&[&output, "nodes.jsonl"]);
    let good = fs::read_file_to_string(&nodes).await.unwrap();
    assert!(!good.is_empty());

    // The update deletes the graph outputs, then fails.
    h.steer(json!({ "fail": "names did not normalize" })).await;
    h.save(&id(2), "two").await;
    h.debounce().await;
    h.ended(KnowledgeRunOutcome::Failed).await;
    assert_eq!(fs::read_file_to_string(&nodes).await.unwrap(), good, "the last good graph is back in output/");
    h.service.stop().await;

    // A daemon that stopped mid-run left output/ empty: the start puts the good graph back and loads it.
    fs::rm(&nodes, RmOptions::default()).await.unwrap();
    let restarted = harness(Setup { appdir: Some(h.appdir.clone()), store: Some(h.store.clone()), ..Default::default() });
    restarted.service.start().await.unwrap();
    assert_eq!(*restarted.graph.loads.borrow(), [output]);
    assert_eq!(fs::read_file_to_string(&nodes).await.unwrap(), good);
    stop_all().await;
}

/// a failed run keeps the error, marks its entries failed, and a later change retries it
#[rt::test]
async fn a_failed_run_keeps_the_error_and_a_later_change_retries_it() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.steer(json!({ "fail": "names did not normalize" })).await;
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.ended(KnowledgeRunOutcome::Failed).await;
    assert!(h.last_run().error.unwrap().contains("normalize_names: names did not normalize"));
    assert_eq!(h.store.link_state(&id(1)), FAILED);
    let (reason, _, resumes_at) = paused(&h.service.status()).unwrap();
    assert_eq!(reason, KnowledgePauseReason::Error);
    assert_eq!(resumes_at.as_deref(), Some("2026-10-23T10:30:20.000Z"), "retried after 30 min");
    assert!(h.last_error().contains("names did not normalize"));

    h.unsteer().await;
    h.save(&id(2), "two").await;
    assert!(is_queued(&h.service.status()), "a new change retries sooner");
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    // The retry resumed the failed run's session (no new ingest): entry 2 goes in the next update.
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.store.link_state(&id(2)), LINKED);
    stop_all().await;
}

/// an update that died after myKG's ingest is re-run from the last good manifest: its edit and delete still land
#[rt::test]
async fn an_update_that_died_after_the_ingest_is_re_run_from_the_last_good_manifest() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    for (i, body) in ["one", "two", "three"].into_iter().enumerate() {
        h.save(&id(i + 1), body).await;
    }
    h.debounce().await;
    h.ran_ok(1).await;
    let paths = mykg_session_paths(&h.mykg_dir, &h.state().await.session.unwrap());

    // myKG rewrites its manifest and evicts the edited and deleted entries' shards, then dies.
    h.steer(json!({ "failAfterEvict": "worker gone" })).await;
    h.save(&id(2), "two, edited").await;
    let removed = h.store.remove(&id(3)).await;
    h.service.entries_changed(&removed);
    h.debounce().await;
    h.ended(KnowledgeRunOutcome::Failed).await;
    assert_eq!(h.store.link_state(&id(2)), FAILED);

    // The retry (30 min later) must still see the edit and the delete.
    h.unsteer().await;
    h.clock.advance(30 * 60_000).await;
    h.until(|h| h.recent().iter().filter(|run| run.outcome != KnowledgeRunOutcome::Running).count() == 3).await;
    let run = h.last_run();
    assert_eq!(run.outcome, KnowledgeRunOutcome::Ok, "{:?}", run.error);
    let mut sources: Vec<String> = lines_of(&paths.nodes).await.iter().map(|node| node["source_files"][0].as_str().unwrap().to_owned()).collect();
    sources.sort();
    assert_eq!(sources, [format!("{}.md", id(1)), format!("{}.md", id(2))], "the edited entry is extracted again and the deleted one is gone");
    let shard = read_json(&path::join(&[&paths.intermediate, "raw_extractions_shards", &format!("{}.md.json", id(2))]));
    assert_eq!(shard["sha"], crypto::sha256_hex("two, edited"));
    assert_eq!(h.store.link_state(&id(2)), LINKED);
    stop_all().await;
}

/// an entry saved after a failed first run, whose session the retry resumes, is linked by an update, not claimed
#[rt::test]
async fn an_entry_saved_after_a_failed_first_run_is_linked_by_an_update() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.steer(json!({ "fail": "names did not normalize" })).await;
    h.save(&id(1), "one").await;
    h.save(&id(2), "two").await;
    h.debounce().await;
    h.ended(KnowledgeRunOutcome::Failed).await;
    h.service.idle().await;
    assert!(h.state().await.resume_session.is_some_and(|session| !session.is_empty()), "the session the failed full run made is resumed next");

    h.unsteer().await;
    h.save(&id(3), "three").await;
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(h.last_run().mode, KnowledgeRunMode::Full);
    // myKG resumed the session without a new ingest: entry 3 is not in it yet.
    assert_ne!(h.store.link_state(&id(3)), LINKED, "never marked linked while it is not in the graph");
    assert_eq!(h.state().await.pending_entry_ids, [id(3)]);
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().mode, KnowledgeRunMode::Update);
    assert_eq!(h.store.link_state(&id(3)), LINKED);
    let output = h.graph.loads.borrow().last().unwrap().clone();
    assert_eq!(lines_of(&format!("{output}/nodes.jsonl")).await.len(), 3);
    stop_all().await;
}

/// turning the plugin off cancels the run and ends its chats; turning it on runs it again
#[rt::test]
async fn turning_the_plugin_off_cancels_the_run() {
    let h = harness(Setup { manual: true, ..Default::default() });
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.until(|h| h.port.sessions.borrow().len() == 1).await;
    h.settings.set(false);
    h.ended(KnowledgeRunOutcome::Cancelled).await;
    assert_eq!(h.port.sessions.borrow()[0].stopped.get(), Some(true), "the chat was interrupted and closed");
    assert_eq!(
        h.service.status(),
        KnowledgeLinkingState::Paused {
            reason: KnowledgePauseReason::PluginOff,
            message: "The Knowledge Graph plugin is off.".into(),
            resumes_at: None,
            pending_entries: 1
        }
    );
    h.port.mode.set(FakeWorkerMode::Auto);
    h.settings.set(true);
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    stop_all().await;
}

/// a recorded run resumed before its error retry leaves no pause behind when the plugin is turned off and on
#[rt::test]
async fn a_run_resumed_before_its_error_retry_leaves_no_pause() {
    let appdir = temp_appdir();
    let mut state = empty_knowledge_linking_state();
    state.current_run = Some(recorded_run("kr_retry", KnowledgeRunRecordMode::Full));
    state.pause = Some(KnowledgePauseRecord {
        reason: KnowledgePauseRecordReason::Error,
        message: "The linking run could not be resumed: disk full".into(),
        resumes_at: Some("2026-10-23T10:20:00.000Z".into()),
        extra: Map::new(),
    });
    write_state(&appdir, &state).await;
    let children = Children::default();
    let h = harness(Setup { appdir: Some(appdir), spawn: Some(children.spawn()), manual: true, ..Default::default() });
    h.service.start().await.unwrap();
    children.started(&h, 1).await;
    h.settings.set(false);
    h.ended(KnowledgeRunOutcome::Cancelled).await;
    h.service.idle().await;
    h.settings.set(true);
    let status = h.service.status();
    assert!(matches!(status, KnowledgeLinkingState::Queued { .. }), "{status:?}");
    stop_all().await;
}

/// rebuild extracts into a fresh session and switches to it only on success
#[rt::test]
async fn a_rebuild_switches_to_its_fresh_session_on_success() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.ran_ok(1).await;
    let before = h.state().await.session.unwrap();
    h.service.rebuild().await.unwrap();
    h.ran_ok(2).await;
    assert_eq!(h.last_run().mode, KnowledgeRunMode::Rebuild);
    let after = h.state().await.session.unwrap();
    assert_ne!(after, before);
    assert_eq!(*h.graph.loads.borrow().last().unwrap(), mykg_session_paths(&h.mykg_dir, &after).output);
    assert!(fs::stat(&mykg_session_paths(&h.mykg_dir, &before).root).await.is_err(), "the old session is removed");
    assert_eq!(fs::readdir(&h.mykg("mykg_sessions")).await.unwrap(), [after]);
    stop_all().await;
}

/// a failed rebuild waits for the error retry like any failed run (no tight loop)
#[rt::test]
async fn a_failed_rebuild_waits_for_the_error_retry() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.ran_ok(1).await;
    h.steer(json!({ "fail": "names did not normalize" })).await;
    h.service.rebuild().await.unwrap();
    h.until(|h| h.last().is_some_and(|run| run.mode == KnowledgeRunMode::Rebuild && run.outcome == KnowledgeRunOutcome::Failed)).await;
    h.service.idle().await;
    let spawned = h.argv().await.len();
    assert!(paused_for(&h.service.status(), KnowledgePauseReason::Error));
    h.clock.advance(1_000).await;
    h.service.idle().await;
    assert_eq!(h.argv().await.len(), spawned, "not started again at once");
    assert!(paused(&h.service.status()).is_some());
    h.unsteer().await;
    h.clock.advance(30 * 60_000).await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().mode, KnowledgeRunMode::Rebuild, "the rebuild is still owed, and runs at the retry");
    assert_eq!(h.argv().await.len(), spawned + 1);
    stop_all().await;
}

/// a rebuild of a graph without entries has nothing to do: linking is idle, also after a restart
#[rt::test]
async fn a_rebuild_of_a_graph_without_entries_has_nothing_to_do() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.service.rebuild().await.unwrap();
    assert_eq!(h.service.status(), KnowledgeLinkingState::Idle);
    assert!(!h.state().await.rebuild_requested);
    stop_all().await;
}

/// a run or a rebuild whose record cannot be written is not left queued: the run waits for the error retry, the rebuild is refused
#[rt::test]
async fn a_run_or_rebuild_that_cannot_be_recorded_is_not_left_queued() {
    let h = harness(Setup::default());
    // A directory in its place: the write's rename fails.
    let path = h.state_path();
    h.service.start().await.unwrap();
    fs::mkdir(&path, MkdirOptions::RECURSIVE).await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.until(|h| paused(&h.service.status()).is_some()).await;
    let status = h.service.status();
    let KnowledgeLinkingState::Paused { reason: KnowledgePauseReason::Error, message, resumes_at, pending_entries: 1 } = &status else { panic!("{status:?}") };
    assert!(message.contains("could not start"), "{message}");
    assert_eq!(resumes_at.as_deref(), Some("2026-10-23T10:30:20.000Z"));
    h.service.rebuild().await.unwrap_err();
    assert_eq!(h.service.status(), status, "nothing is queued for the refused rebuild");
    fs::rm(&path, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
    h.clock.advance(ERROR_RETRY_MS).await;
    h.ran_ok(1).await;
    assert_eq!(h.last_run().mode, KnowledgeRunMode::Full);
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    stop_all().await;
}

/// a run whose end cannot be recorded, or that cannot be resumed, stays recorded and is resumed at the error retry
#[rt::test]
async fn a_run_whose_end_cannot_be_recorded_is_resumed_at_the_error_retry() {
    let h = harness(Setup::default());
    h.store.fail_states.set(true);
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    let paused_with = |why: &'static str| move |h: &Harness| paused(&h.service.status()).is_some_and(|(_, message, _)| message.contains(why));
    h.until(paused_with("end could not be recorded: disk full")).await;
    h.service.idle().await;
    let run = h.state().await.current_run.unwrap().id;
    h.store.fail_states.set(false);

    // The retry cannot write myKG's config (a directory in its place).
    let config = h.mykg("mykg_config.yaml");
    fs::rm(&config, RmOptions::default()).await.unwrap();
    fs::mkdir(&config, MkdirOptions::default()).await.unwrap();
    h.clock.advance(ERROR_RETRY_MS).await;
    h.until(paused_with("could not be resumed")).await;
    assert_eq!(h.state().await.current_run.unwrap().id, run);

    fs::rm(&config, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
    h.clock.advance(ERROR_RETRY_MS).await;
    h.ran_ok(1).await;
    assert_eq!(h.last_run().id, run);
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    stop_all().await;
}

/// only the run's own worker chats pass the worker gate
#[rt::test]
async fn only_the_runs_own_chats_pass_the_worker_gate() {
    let h = harness(Setup { manual: true, ..Default::default() });
    h.service.start().await.unwrap();
    let indexer = |run_id: &str| SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: run_id.into() });
    assert!(!h.service.is_active_worker(Some(&indexer("x"))));
    h.save(&id(1), "one").await;
    h.debounce().await;
    h.until(|h| h.port.sessions.borrow().len() == 1).await;
    let run_id = h.port.sessions.borrow()[0].run_id.clone();
    assert!(h.service.is_active_worker(Some(&indexer(&run_id))));
    assert!(!h.service.is_active_worker(Some(&indexer("kr_other"))));
    let workflow = WorkflowSessionOwner { workflow_id: "w".into(), run_id, node_id: "n".into(), ..Default::default() };
    assert!(!h.service.is_active_worker(Some(&SessionOwner::Workflow(workflow))));
    assert!(!h.service.is_active_worker(None));
    h.settings.set(false);
    h.service.idle().await;
    stop_all().await;
}

// Runs held off while the graph's files are copied

/// no run starts while a copy holds them off; the run that came due starts once it lets go
#[rt::test]
async fn no_run_starts_while_a_copy_holds_them_off() {
    let h = harness(Setup::default());
    h.service.start().await.unwrap();
    h.save(&id(1), "entry 1").await;
    let held: Deferred<()> = Deferred::new();
    let (service, wait) = (h.service.clone(), held.promise());
    let copy = rt::spawn(async move {
        let task = || async move {
            wait.await;
            Ok("copied")
        };
        service.without_runs(task).await
    });
    // The debounce ends while the copy is still reading.
    h.debounce().await;
    flush_async().await;
    // No run was recorded or is starting: a second copy is let in (it is refused as soon as one is).
    assert_eq!(h.service.without_runs(|| async { Ok("a second copy") }).await.unwrap(), "a second copy");
    assert!(is_queued(&h.service.status()), "the save still waits");
    held.resolve(());
    assert_eq!(copy.await.unwrap(), "copied");
    h.clock.advance(1).await;
    h.ran_ok(1).await;
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    stop_all().await;
}

/// a recorded run loaded while a copy holds runs off is resumed once it lets go, not by a start or a settings change
#[rt::test]
async fn a_recorded_run_loaded_while_a_copy_holds_runs_off_is_resumed_once_it_lets_go() {
    let children = Children::default();
    let first = harness(Setup { spawn: Some(children.spawn()), manual: true, ..Default::default() });
    first.service.start().await.unwrap();
    first.save(&id(1), "one").await;
    first.debounce().await;
    children.started(&first, 1).await;
    first.service.stop().await;

    let h = harness(Setup {
        appdir: Some(first.appdir.clone()),
        store: Some(first.store.clone()),
        spawn: Some(children.spawn()),
        manual: true,
        ..Default::default()
    });
    let held: Deferred<()> = Deferred::new();
    let (service, wait) = (h.service.clone(), held.promise());
    let copy = rt::spawn(async move { service.without_runs(|| async move { Ok(wait.await) }).await });
    flush_async().await;
    h.service.start().await.unwrap();
    h.settings.set(true);
    flush_async_rounds(20).await;
    assert_eq!(children.len(), 1, "the files are still being copied");
    held.resolve(());
    copy.await.unwrap();
    h.until(|h| is_running(&h.service.status())).await;
    assert_eq!(children.len(), 2);
    stop_all().await;
}

/// a recorded run is not launched while a start still reads the graph, and the start launches it
#[rt::test]
async fn a_recorded_run_is_not_launched_while_a_start_still_reads_the_graph() {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), manual: true, ..Default::default() });
    write_in(&mykg_session_paths(&h.mykg_dir, OLD_SESSION).nodes, "{\"id\":\"a\"}\n");
    let mut state = empty_knowledge_linking_state();
    state.session = Some(OLD_SESSION.into());
    state.current_run = Some(recorded_run("kr_left", KnowledgeRunRecordMode::Update));
    write_state(&h.appdir, &state).await;
    let (reached, read): (Deferred<()>, Deferred<()>) = (Deferred::new(), Deferred::new());
    h.graph.gate.replace(Some((reached.clone(), read.promise())));
    let service = h.service.clone();
    let starting = rt::spawn(async move { service.start().await });
    reached.promise().await;
    h.settings.set(true);
    flush_async_rounds(20).await;
    assert_eq!(children.len(), 0, "the start may still be putting the last good graph back");
    read.resolve(());
    starting.await.unwrap();
    assert_eq!(children.len(), 1);
    stop_all().await;
}

/// a copy is refused while a run is recorded, running or waiting to resume
#[rt::test]
async fn a_copy_is_refused_while_a_run_is_recorded() {
    let h = harness(Setup { accounts: vec!["a1"], behaviour: vec![("a1", limited(RESETS))], ..Default::default() });
    h.settings.concurrency(1);
    h.service.start().await.unwrap();
    for i in 1..=2 {
        h.save(&id(i), &format!("entry {i}")).await;
    }
    h.debounce().await;
    h.until(|h| paused(&h.service.status()).is_some()).await;
    let copied = Rc::new(Cell::new(false));
    let done = copied.clone();
    let refused = h.service.without_runs(|| async move { Ok(done.set(true)) }).await.unwrap_err();
    assert_eq!(refused.downcast_ref::<KnowledgeError>().unwrap().code, KnowledgeErrorCode::Busy);
    assert!(!copied.get());
    stop_all().await;
}

// Pair-check chats a crashed daemon left

/// are interrupted, their tokens counted, closed and marked done at start; a run's own chats are left to its resume
#[rt::test]
async fn the_pair_check_chats_a_crashed_daemon_left_are_closed() {
    let h = harness(Setup::default());
    let worker = |session_id: &str, run_id: &str, state: &str| {
        json!({ "sessionId": session_id, "accountId": "a1", "runId": run_id, "state": state, "tasks": 1, "startedAt": "2026-10-23T09:00:00.000Z", "finishedAt": null })
    };
    let state = json!({
        "version": 1,
        "workers": [
            worker("pair-1", "kp_aaaaaaaaaaaa", "running"),
            worker("pair-2", "kp_aaaaaaaaaaaa", "running"),
            worker("pair-old", "kp_000000000000", "done"),
            worker("run-1", "kr_bbbbbbbbbbbb", "running")
        ],
        "tokens": { "total": { "in": 10, "out": 1 }, "byDay": {} }
    });
    write_in(&h.state_path(), &json::stringify(&state));
    h.port.foreign_usage.borrow_mut().insert("pair-1".into(), count(700, 70));
    h.port.foreign_usage.borrow_mut().insert("pair-2".into(), count(300, 30));
    h.service.start().await.unwrap();
    h.service.pair_checks_idle().await;
    let calls = h.port.calls.borrow().clone();
    for id in ["pair-1", "pair-2"] {
        let own: Vec<_> = calls.iter().filter(|call| call.ends_with(&format!(":{id}"))).collect();
        assert_eq!(own, [&format!("interrupt:{id}"), &format!("usage:{id}"), &format!("stop:{id}")], "{id}");
    }
    assert!(!calls.iter().any(|call| call.ends_with(":run-1") || call.ends_with(":pair-old")));
    let snapshot = h.service.snapshot();
    assert_eq!(snapshot.tokens.total, count(1010, 101));
    let done = KnowledgeWorkerState::Done;
    assert_eq!(
        snapshot.workers.iter().map(|w| (&*w.session_id, w.state)).collect::<Vec<_>>(),
        [("pair-1", done), ("pair-2", done), ("pair-old", done), ("run-1", KnowledgeWorkerState::Running)]
    );
    h.service.stop().await;
    let state = h.state().await;
    assert_eq!((state.tokens.total.in_, state.tokens.total.out), (1010, 101));
    let closed = state.workers.iter().filter(|w| w.session_id == "pair-1" || w.session_id == "pair-2");
    assert!(closed.into_iter().all(|w| w.state == KnowledgeWorkerRecordState::Done && w.finished_at.is_some()));
    stop_all().await;
}

// A state.json that cannot be read

/// fails the start and is not written over
#[rt::test]
async fn a_state_that_cannot_be_read_fails_the_start() {
    let h = harness(Setup::default());
    let file = h.state_path();
    fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await.unwrap();
    // A link to itself: every read fails, a write's rename would replace it.
    fs::symlink(&file, &file).await.unwrap();
    assert_eq!(h.service.start().await.unwrap_err().code(), Some("ELOOP"));
    h.save(&id(1), "one").await;
    h.service.stop().await;
    assert!(fs::lstat(&file).await.unwrap().is_symbolic_link());
    stop_all().await;
}

// A state.json a newer Orquester wrote

const NEWER_SESSION: &str = "2026-10-20T08-00-00";

/// Writes a version 2 state with `pending` as its pending entries; its text.
async fn newer_state(h: &Harness, pending: Value) -> String {
    write_in(&mykg_session_paths(&h.mykg_dir, NEWER_SESSION).nodes, "{\"id\":\"a\",\"type\":\"Person\"}\n");
    let state = json!({
        "version": 2,
        "session": NEWER_SESSION,
        "pendingEntryIds": pending,
        "currentRun": {
            "id": "kr_newer", "mode": "update", "startedAt": "2026-10-23T09:00:00.000Z", "session": NEWER_SESSION, "entryIds": [id(1)],
            "entryHashes": {}, "tasks": 0, "tokensIn": 0, "tokensOut": 0, "pid": null, "pidStartTime": null, "stage": "newer"
        },
        "recentRuns": [{
            "id": "kr_0", "mode": "full", "startedAt": "t0", "finishedAt": "t1", "durationMs": 5, "entries": 1, "tasks": 3, "tokensIn": 10,
            "tokensOut": 4, "outcome": "ok", "error": null
        }],
        "futureField": { "kept": true }
    });
    let text = format!("{}\n", json::stringify_pretty(&state, 2));
    write_in(&h.state_path(), &text);
    text
}

/// keeps the session and runs, links nothing, says why, and rewrites the file with its version and unknown fields
#[rt::test]
async fn a_newer_state_is_kept_and_nothing_is_linked() {
    let children = Children::default();
    let h = harness(Setup { spawn: Some(children.spawn()), ..Default::default() });
    newer_state(&h, json!([])).await;
    h.service.start().await.unwrap();
    let output = mykg_session_paths(&h.mykg_dir, NEWER_SESSION).output;
    assert_eq!(*h.graph.loads.borrow(), [output.clone()], "the recorded graph is still served");
    assert_eq!(h.service.graph_dir(), Some(output));
    let (reason, message, _) = paused(&h.service.status()).unwrap();
    assert_eq!(reason, KnowledgePauseReason::Error);
    assert!(message.contains("newer Orquester"));
    assert!(h.last_error().contains("newer Orquester"));
    assert_eq!(h.recent().iter().map(|run| &*run.id).collect::<Vec<_>>(), ["kr_0"]);

    h.save(&id(2), "two").await;
    h.service.rebuild().await.unwrap();
    h.clock.advance(60 * 60_000).await;
    h.service.idle().await;
    assert_eq!(children.len(), 0, "no myKG child on a newer build's session");
    assert!(paused(&h.service.status()).is_some());
    let written = read_json(&h.state_path());
    assert_eq!(written["version"], 2);
    assert_eq!(written["futureField"], json!({ "kept": true }));
    assert_eq!(written["currentRun"]["stage"], "newer");
    assert_eq!(written["pendingEntryIds"], json!([id(2)]));
    assert!(written["lastError"].is_null(), "the notice is not written into the newer file");
    let files = fs::readdir(&path::dirname(&h.state_path())).await.unwrap();
    assert!(!files.iter().any(|name| name.contains("unreadable")), "never moved aside");
    stop_all().await;
}

/// never writes over a newer file holding a field this build cannot read
#[rt::test]
async fn a_newer_state_with_an_unreadable_field_is_never_written_over() {
    let h = harness(Setup::default());
    let text = newer_state(&h, json!({ "byCollection": { "c1": [id(1)] } })).await;
    h.service.start().await.unwrap();
    assert!(paused(&h.service.status()).is_some());
    h.save(&id(2), "two").await;
    h.service.rebuild().await.unwrap();
    assert_eq!(fs::read_file_to_string(&h.state_path()).await.unwrap(), text, "byte for byte as the newer build wrote it");
    stop_all().await;
}

// Behind another graph's run

/// (Not in TS's tests.) The status names the graph whose run it waits for; asking for that name may call this service back.
#[rt::test]
async fn the_status_names_the_graph_it_waits_behind_with_nothing_borrowed() {
    let turn = Rc::new(KnowledgeLinkingTurn::new());
    let waiting: Rc<RefCell<Weak<KnowledgeLinkingService>>> = Rc::default();
    let asked = waiting.clone();
    let name: Rc<dyn Fn() -> String> = Rc::new(move || {
        if let Some(service) = asked.borrow().upgrade() {
            service.entries_changed(&change(KnowledgeEntryChangeKind::Edited, &id(2)));
        }
        "Legal".into()
    });
    let legal: Rc<dyn KnowledgeLinkingTurnMember> = Rc::new(TurnMember { graph_id: "kg_legal".into(), graph_name: Some(name), service: Weak::new() });
    assert!(turn.take(&legal, KnowledgeLinkingTurnKind::Run));
    let children = Children::default();
    let shared = KnowledgeLinkingSharedTurn { turn: turn.clone(), graph_id: "main".into(), graph_name: Rc::new(|| "Main".into()) };
    let extra: Extra = Box::new(move |options| options.turn = Some(shared));
    let h = harness(Setup { spawn: Some(children.spawn()), extra: Some(extra), ..Default::default() });
    h.service.start().await.unwrap();
    h.save(&id(1), "one").await;
    h.debounce().await;
    flush_async_rounds(20).await;
    waiting.replace(Rc::downgrade(&h.service));
    let behind = |state: KnowledgeLinkingState| match state {
        KnowledgeLinkingState::Queued { pending_entries, behind, .. } => (pending_entries, behind.map(|graph| (graph.graph_id, graph.name))),
        other => panic!("{other:?}"),
    };
    let named = Some(("kg_legal".to_owned(), "Legal".to_owned()));
    assert_eq!(behind(h.service.status()), (1, named.clone()));
    assert_eq!(behind(h.service.status()), (2, named), "the change made meanwhile is queued");
    assert_eq!(children.len(), 0);
    turn.leave(&legal);
    children.started(&h, 1).await;
    stop_all().await;
}

// Phase 2: neighbour context, automatic re-linking, link gaps, pair checks

/// Search and the concept graph as linking reads them: every entry close to every other, sharing one concept.
struct FakeView {
    index: Rc<FakeVectorIndex>,
    concepts: RefCell<HashMap<String, Rc<[KnowledgeConceptRef]>>>,
    /// `None`: the view does not know its revision.
    revision: Cell<Option<i64>>,
    /// `None`: the view does not say when the vectors have loaded.
    settled: RefCell<Option<Promise<()>>>,
}
fn concept(r#type: &str, id: &str, name: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: r#type.into() }
}
impl FakeView {
    fn new() -> Rc<Self> {
        let index = Rc::new(FakeVectorIndex::new());
        index.limits.set(None); // no embedder yet: no context, no re-linking
        Rc::new(Self { index, concepts: RefCell::default(), revision: Cell::new(None), settled: RefCell::default() })
    }
    fn link(&self, id: &str, concepts: impl IntoIterator<Item = KnowledgeConceptRef>) {
        self.concepts.borrow_mut().insert(id.into(), concepts.into_iter().collect());
    }
    /// The embedder is loaded and the entries have vectors and concepts.
    fn ready(&self, ids: &[String]) {
        self.index.limits.set(Some(FAKE_THRESHOLDS));
        for (i, id) in ids.iter().enumerate() {
            self.index.set(id, [around(16, 0, (i % 15) + 1, 0.9)]);
            self.link(id, [concept("Tactic", "tactic-shared", "Shared tactic"), concept("Tool", &format!("tool-{i}"), &format!("Tool {i}"))]);
        }
    }
    fn extra(self: &Rc<Self>) -> Option<Extra> {
        self.rounds(Vec::new())
    }
    /// With these round task sources.
    fn rounds(self: &Rc<Self>, sources: Vec<Rc<dyn KnowledgeRoundTaskSource>>) -> Option<Extra> {
        let view = self.clone();
        Some(Box::new(move |options| {
            options.graph_view = Some(view);
            options.round_tasks = sources;
        }))
    }
}
impl KnowledgeLinkGraphView for FakeView {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.index.clone()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        self.concepts.borrow().get(entry_id).cloned().unwrap_or_default()
    }
    fn contradicting(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
    fn graph_revision(&self) -> Option<i64> {
        self.revision.get()
    }
    fn vectors_settled(&self) -> Option<LocalBoxFuture<'static, Result<()>>> {
        let settled = self.settled.borrow().clone()?;
        Some(Box::pin(async move { Ok(settled.await) }))
    }
}

/// re-links entries linked without context in batches of 25 once no save waits, myKG really asks again, and the status counts
#[rt::test]
async fn entries_linked_without_context_are_re_linked_in_batches() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    h.service.start().await.unwrap();
    let ids = ids(30);
    for id in &ids {
        h.save(id, &format!("Author: A\n\n# {id}\n\nbody of {id}")).await;
    }
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(h.store.link_contexts.borrow().len(), 0, "linked before context could be built: no version");
    assert_eq!(h.relink(), None, "no embedder: nothing to re-link yet");
    assert_eq!(h.with_context(), 0);

    // The embedder is loaded; any environment change reschedules.
    graph.ready(&ids);
    h.settings.set(true);
    assert_eq!(h.relink(), Some((30, 0, 30)));
    h.debounce().await;
    h.ran_ok(2).await;
    let second = h.last_run();
    assert_eq!(second.mode, KnowledgeRunMode::Update);
    assert_eq!(second.entries, 25, "at most 25 per run");
    assert_eq!(second.tasks, 25, "myKG asked again for every entry of the batch (manifest keys dropped, cached answers cleared)");
    assert_eq!(h.with_context(), 25, "and every one of those tasks carried the neighbour context");
    assert_eq!(h.store.link_contexts.borrow().len(), 25);
    assert_eq!(h.relink(), Some((5, 25, 30)));
    let state = h.state().await;
    assert_eq!(state.schema.changed_since, 0, "re-linked entries never count toward schema growth");
    assert_eq!(state.relink.prepared.len(), 0);

    h.debounce().await;
    h.ran_ok(3).await;
    assert_eq!(h.last_run().entries, 5);
    assert_eq!(h.with_context(), 30);
    assert!(ids.iter().all(|id| h.store.context_of(id) == Some(LINK_CONTEXT_VERSION)));
    assert_eq!(h.relink(), None, "nothing left");
    assert_eq!(h.state().await.relink.done, 0, "the next wave counts from zero");
    assert!(h.argv().await[1..].iter().all(|argv| argv.iter().any(|arg| arg == "--update")));
    // Nothing more to do: no further run.
    h.clock.advance(60_000).await;
    h.service.idle().await;
    assert_eq!(h.recent().len(), 3);
    stop_all().await;
}

/// after a restart, re-linking starts once the entry vectors have loaded: no entry change or setting change is needed
#[rt::test]
async fn re_linking_starts_once_the_vectors_have_loaded() {
    let graph = FakeView::new();
    let first = harness(Setup { extra: graph.extra(), ..Default::default() });
    let ids = ids(3);
    // Linked before phase 2 (no context version), then the daemon stops.
    first.service.start().await.unwrap();
    first.save_all(&ids).await;
    first.debounce().await;
    first.ran_ok(1).await;
    first.service.stop().await;

    // The next start: the embedder is there, but the vectors are still loading.
    let loaded: Deferred<()> = Deferred::new();
    graph.index.limits.set(Some(FAKE_THRESHOLDS));
    graph.settled.replace(Some(loaded.promise()));
    let second =
        harness(Setup { appdir: Some(first.appdir.clone()), store: Some(first.store.clone()), extra: graph.extra(), ..Default::default() });
    second.service.start().await.unwrap();
    assert_eq!(second.relink(), None, "no vectors yet: nothing to re-link");
    second.clock.advance(60_000).await;
    assert_eq!(second.recent().len(), 1, "no run while the vectors load");

    // They load (nothing else happens): linking looks again and re-links.
    graph.ready(&ids);
    loaded.resolve(());
    second.until(|h| h.relink().is_some()).await;
    assert_eq!(second.relink(), Some((3, 0, 3)));
    second.debounce().await;
    second.ran_ok(2).await;
    assert_eq!(second.last_run().entries, 3);
    assert_eq!(second.with_context(), 3);
    stop_all().await;
}

/// a waiting save goes first; the plugin switched off pauses re-linking; a restart resumes the batch without asking again what it already answered
#[rt::test]
async fn a_restart_resumes_the_re_link_batch_with_its_answers() {
    let graph = FakeView::new();
    let first = harness(Setup { accounts: vec!["a1"], extra: graph.extra(), ..Default::default() });
    first.settings.concurrency(1);
    let batch = ids(3);
    // Linked before phase 2 (no context version): a first run with no embedder.
    first.service.start().await.unwrap();
    first.save_all(&batch).await;
    first.debounce().await;
    first.ran_ok(1).await;
    graph.ready(&ids(4));

    // A save arrives as re-linking becomes possible: its run carries only the save.
    first.save(&id(4), "a new save").await;
    first.debounce().await;
    first.ran_ok(2).await;
    assert_eq!(first.last_run().entries, 1, "the save is served first, alone");
    assert_eq!(first.store.context_of(&id(4)), Some(LINK_CONTEXT_VERSION), "linked with context");
    assert_eq!(first.relink(), Some((3, 0, 3)));

    // Plugin off: re-linking waits with the rest.
    first.settings.set(false);
    first.clock.advance(60_000).await;
    assert!(paused(&first.service.status()).is_some());
    assert_eq!(first.recent().len(), 2, "no run while off");
    assert_eq!(first.relink(), Some((3, 0, 3)));

    // On again: the re-link run starts, answers one task, then the only account hits its limit.
    first.port.behaviour.borrow_mut().insert("a1".into(), limited(RESETS));
    first.settings.set(true);
    first.debounce().await;
    first.until(|h| paused_for(&h.service.status(), KnowledgePauseReason::UsageLimit)).await;
    let persisted = first.state().await;
    let run = persisted.current_run.unwrap();
    assert_eq!(run.relink_entry_ids.as_ref(), Some(&batch));
    assert_eq!(persisted.relink.prepared, batch, "prepared before the child was spawned");
    first.service.stop().await;

    let second = harness(Setup {
        appdir: Some(first.appdir.clone()),
        store: Some(first.store.clone()),
        accounts: vec!["b1"],
        extra: graph.extra(),
        ..Default::default()
    });
    second.service.start().await.unwrap();
    // The same run, resumed.
    second.until(move |h| h.last().is_some_and(|last| last.id == run.id && last.outcome == KnowledgeRunOutcome::Ok)).await;
    assert_eq!(second.inputs_of("pass2").len(), 2, "the answer given with context before the restart was kept, not cleared again");
    assert_eq!(second.with_context(), 2);
    assert!(batch.iter().all(|id| first.store.context_of(id) == Some(LINK_CONTEXT_VERSION)));
    assert_eq!(second.relink(), None);
    stop_all().await;
}

/// records the context version only for entries whose task was shown context; never re-links an entry without a vector
#[rt::test]
async fn only_entries_shown_context_record_its_version() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    h.service.start().await.unwrap();
    let all = ids(4);
    h.save_all(&all).await;
    h.debounce().await;
    h.ran_ok(1).await;
    // 1 and 2 are close and have concepts; 3 has a vector but no neighbour close enough; 4 has none yet.
    graph.ready(&ids(2));
    graph.index.set(&id(3), [axis(16, 15)]);
    h.settings.set(true);
    assert_eq!(h.relink(), Some((3, 0, 3)), "no vector: not taken");
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().entries, 3);
    assert_eq!(h.with_context(), 2);
    let version = Some(LINK_CONTEXT_VERSION);
    assert_eq!(
        all.iter().map(|id| h.store.context_of(id)).collect::<Vec<_>>(),
        [version, version, None, None],
        "3 was re-linked without a context block: no version"
    );
    let state = h.state().await;
    let mut attempts: Vec<String> = state.relink.attempts.keys().cloned().collect();
    attempts.sort();
    assert_eq!(attempts, ids(3));
    assert_eq!(state.current_run, None);
    assert_eq!(h.relink(), None, "3 is not taken again at this version and content");
    h.clock.advance(60_000).await;
    h.service.idle().await;
    assert_eq!(h.recent().len(), 2, "no run re-links 3 again");
    // Once 4 has a vector it is re-linked.
    graph.ready(&[id(1), id(2), id(4)]);
    h.settings.set(true);
    h.debounce().await;
    h.ran_ok(3).await;
    assert_eq!(h.last_run().entries, 1);
    assert_eq!(h.store.context_of(&id(4)), version);
    stop_all().await;
}

/// a context version that cannot be saved never re-links the entry again and again
#[rt::test]
async fn a_context_version_that_cannot_be_saved_is_not_retried_for_ever() {
    let graph = FakeView::new();
    let appdir = temp_appdir();
    let store = FakeStore::new(&appdir, true);
    let h = harness(Setup { appdir: Some(appdir), store: Some(store), extra: graph.extra(), ..Default::default() });
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    graph.ready(&ids(2));
    h.settings.set(true);
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().entries, 2);
    assert_eq!(h.store.link_contexts.borrow().len(), 0, "the version could not be saved");
    assert_eq!(h.relink(), None);
    for _ in 0..3 {
        h.clock.advance(60_000).await;
    }
    h.service.idle().await;
    assert_eq!(h.recent().len(), 2, "no second re-link of the same entries");
    stop_all().await;
}

/// a re-link that fails to extract an entry is retried twice, then given up on and reported
#[rt::test]
async fn a_re_link_that_keeps_failing_is_given_up_on() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    graph.ready(&ids(2));
    h.steer(json!({ "failFiles": [format!("{}.md", id(1))] })).await;
    h.settings.set(true);
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.store.link_state(&id(1)), FAILED, "its re-link failed: out of the graph");
    assert_eq!(h.store.context_of(&id(2)), Some(LINK_CONTEXT_VERSION));
    assert_eq!(h.relink(), Some((1, 2, 3)), "due a retry");
    // Two retries, each failing again.
    for runs in [3, 4] {
        h.debounce().await;
        h.ran_ok(runs).await;
        assert_eq!(h.last_run().entries, 1);
        assert_eq!(h.store.link_state(&id(1)), FAILED);
    }
    assert_eq!(h.relink(), None, "given up on");
    let error = h.last_error();
    let at = error.find("failed 3 times").expect(&error);
    assert!(error[at..].contains(&id(1)), "{error}");
    assert_eq!(h.state().await.relink.attempts[&id(1)].failures, 3);
    for _ in 0..3 {
        h.clock.advance(60_000).await;
    }
    h.service.idle().await;
    assert_eq!(h.recent().len(), 4, "no fourth try");
    stop_all().await;
}

/// a re-link that failed once is retried and, linked this time, is back in the graph
#[rt::test]
async fn a_re_link_that_failed_once_is_retried() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    h.service.start().await.unwrap();
    h.save(&id(1), "body of 1").await;
    h.save(&id(2), "body of 2").await;
    h.debounce().await;
    h.ran_ok(1).await;
    graph.ready(&ids(2));
    h.steer(json!({ "failFiles": [format!("{}.md", id(1))] })).await;
    h.settings.set(true);
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.store.link_state(&id(1)), FAILED);
    h.unsteer().await;
    h.debounce().await;
    h.ran_ok(3).await;
    assert_eq!(h.store.link_state(&id(1)), LINKED);
    assert_eq!(h.store.context_of(&id(1)), Some(LINK_CONTEXT_VERSION));
    assert_eq!(h.state().await.relink.attempts[&id(1)].failures, 0);
    assert_eq!(h.relink(), None);
    stop_all().await;
}

// Phase 2: link-gap scans

async fn gap_pairs(h: &Harness) -> Vec<String> {
    let mut pairs: Vec<String> = h.state().await.relink.gap_pairs.keys().cloned().collect();
    pairs.sort();
    pairs
}
fn gap(a: usize, b: usize) -> String {
    format!("{} {}", id(a), id(b))
}
fn gap_queued(h: &Harness) -> Vec<String> {
    let mut queued: Vec<String> = h.service.gap_queued().into_iter().collect();
    queued.sort();
    queued
}

/// a graph load that changed nothing the scan reads (the vectors, the graph's content) is not scanned again
#[rt::test]
async fn an_unchanged_graph_is_not_scanned_again() {
    let graph = FakeView::new();
    graph.revision.set(Some(1));
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    graph.ready(&ids(3));
    graph.link(&id(3), [concept("Tool", "tool-x", "X")]);
    h.service.start().await.unwrap();
    h.save_all(&ids(3)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    assert_eq!(gap_pairs(&h).await, [gap(1, 3), gap(2, 3)]);
    // What a scan would read now differs, but neither the vectors nor the graph's revision moved (so the scan is known to find what it found): the gap run's load
    // scans nothing.
    graph.link(&id(1), [concept("Tool", "tool-y", "Y")]);
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().entries, 3, "the gap run");
    assert_eq!(gap_pairs(&h).await, [gap(1, 3), gap(2, 3)], "not scanned again");
    // The graph's content moves: the next load scans.
    graph.revision.set(Some(2));
    h.save(&id(4), "body of 4").await;
    h.debounce().await;
    h.ran_ok(3).await;
    assert_eq!(gap_pairs(&h).await, [gap(1, 2), gap(1, 3), gap(2, 3)]);
    stop_all().await;
}

// Phase 2: link gaps and pair checks

/// after a graph load, link gaps are queued once; a pair-check round answers close pairs and counts its tokens
#[rt::test]
async fn link_gaps_are_queued_once_and_a_round_checks_close_pairs() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    let ids = ids(3);
    graph.ready(&ids);
    // Entry 3 shares no concept with the others although it is as close: a link gap with each.
    graph.link(&id(3), [concept("Tool", "tool-x", "X")]);
    h.service.start().await.unwrap();
    h.save_all(&ids).await;
    let recorded = h.checked(|checks| !checks.all().is_empty());
    h.debounce().await;
    h.ran_ok(1).await;
    assert!(ids.iter().all(|id| h.store.context_of(id) == Some(LINK_CONTEXT_VERSION)), "linked with context from the start");
    assert_eq!(gap_queued(&h), ids, "both entries of each gap pair are queued");
    assert_eq!(gap_pairs(&h).await, [gap(1, 3), gap(2, 3)]);

    // The gap entries are re-linked by the next run; the same gaps are not queued again (same hashes).
    h.debounce().await;
    h.ran_ok(2).await;
    assert_eq!(h.last_run().entries, 3);
    assert!(h.service.gap_queued().is_empty());

    // Then linking is idle: the round checks the pair sharing a Tactic (1, 2).
    recorded.await;
    h.service.pair_checks_idle().await;
    let checks: Vec<_> = h.service.pair_checks.all().into_iter().map(|c| (c.a, c.b, c.verdict.to_string())).collect();
    assert_eq!(checks, [(id(1), id(2), "consistent".to_owned())]);
    let state = h.state().await;
    let run_tokens: i64 = state.recent_runs.iter().map(|run| run.tokens_in).sum();
    assert!(state.tokens.total.in_ > run_tokens, "the round's chats count too");
    assert!(state.workers.iter().any(|w| w.run_id.starts_with("kp_") && w.state == KnowledgeWorkerRecordState::Done));
    // An edit: its gap pairs are worth another try (new hashes); the pair checked stays checked.
    h.save(&id(3), "body of 3, edited").await;
    h.debounce().await;
    h.ran_ok(3).await;
    assert_eq!(gap_queued(&h), ids, "queued again after the edit");
    h.debounce().await;
    h.ran_ok(4).await;
    flush_async_rounds(20).await;
    h.service.pair_checks_idle().await;
    assert_eq!(h.service.pair_checks.all().len(), 1);
    assert_eq!(h.inputs_of("pair-check").len(), 1, "each pair is checked once per pair of content hashes");
    stop_all().await;
}

/// a consistent check on input version 1 that saw a cut body is asked again once, with excerpts, and recorded on the current version
#[rt::test]
async fn a_version_1_check_of_a_cut_body_is_asked_again_once() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    graph.ready(&ids(3));
    graph.link(&id(3), [concept("Tool", "tool-x", "X")]);
    let steps: Vec<String> = (0..100).map(|i| format!("Step {i}: filler line number {i} about phones.")).collect();
    let bodies = [
        format!("{}\nUse Gmail specifically, never Outlook.", steps.join("\n")),
        "make an outlook/proton email for the account".to_owned(),
        "body of 3".to_owned(),
    ];
    assert!(bodies[0].len() > PAIR_CHECK_BODY_CHARS, "longer than the old cut, and excerpted now");
    let v1 = json!({
        "a": id(1), "b": id(2), "hashA": crypto::sha256_hex(&bodies[0]), "hashB": crypto::sha256_hex(&bodies[1]), "verdict": "consistent",
        "note": "Same playbook.", "checkedAt": "t"
    });
    let file = knowledge_pair_checks_path(h.appdir.path(), None);
    write_in(&file, &json::stringify(&json!({ "version": 1, "checks": [v1] })));
    h.service.start().await.unwrap();
    for (i, body) in bodies.iter().enumerate() {
        h.save(&id(i + 1), body).await;
    }
    let reasked = h.checked(|checks| checks.get(&id(1), &id(2)).is_some_and(|check| check.note.as_deref() == Some("Both say the same.")));
    h.debounce().await;
    h.ran_ok(1).await;
    // The gap entries are re-linked first; then linking is idle and the round runs.
    h.debounce().await;
    h.ran_ok(2).await;
    reasked.await;
    h.service.pair_checks_idle().await;
    let asked = h.inputs_of("pair-check");
    assert_eq!(asked.len(), 1, "the version-1 check of the cut body is asked again");
    assert!(asked[0].input.contains("Use Gmail specifically, never Outlook."), "with the passage that bears on the other entry");
    assert!(asked[0].input.contains("(Excerpts chosen for relevance to the other entry"));
    h.service.pair_checks.flush().await;
    let written = read_json(&file);
    let checks: Vec<_> = written["checks"].as_array().unwrap().iter().map(|c| json!([c["a"], c["b"], c["inputVersion"], c["note"]])).collect();
    assert_eq!(checks, [json!([id(1), id(2), PAIR_CHECK_INPUT_VERSION, "Both say the same."])]);

    // The next rounds (gap re-links, an edit elsewhere) do not ask it again.
    h.save(&id(3), "body of 3, edited").await;
    h.debounce().await;
    h.ran_ok(3).await;
    h.debounce().await;
    h.ran_ok(4).await;
    h.service.pair_checks_idle().await;
    let names_both = |input: &FakeWorkerInput| [id(1), id(2)].iter().all(|id| input.input.contains(&format!("({id})")));
    assert_eq!(h.inputs_of("pair-check").iter().filter(|input| names_both(input)).count(), 1, "asked again once");
    stop_all().await;
}

/// more candidates than a round takes: rounds follow one another until every pair is checked, each once
#[rt::test]
async fn rounds_follow_one_another_until_every_pair_is_checked() {
    let graph = FakeView::new();
    let h = harness(Setup { extra: graph.extra(), ..Default::default() });
    // Nine close entries sharing a Tactic: 36 pairs, more than one round's 30.
    graph.ready(&ids(9));
    h.service.start().await.unwrap();
    h.save_all(&ids(9)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    assert!(36 > PAIR_CHECK_MAX_PER_RUN);
    h.until(|h| h.service.pair_checks.all().len() >= 36).await;
    h.service.pair_checks_idle().await;
    assert_eq!(h.inputs_of("pair-check").len(), 36, "each pair once");
    assert_eq!(h.rounds(), 2, "30, then the 6 left; then none");
    stop_all().await;
}

// Round task sources

const ROUND_SYSTEM: &str = r#"Answer {"ok": true}."#;
fn round_task(item: &str) -> KnowledgeRoundTask {
    KnowledgeRoundTask { label: format!("round-test {item}"), system: ROUND_SYSTEM.into(), user: format!("Item {item}"), payload: json!({ "item": item }) }
}
/// The attempt key of the round-test source's task for `item`: its task id (myKG's, of its prompt and label).
fn round_task_key(item: &str) -> String {
    crypto::sha256_hex(format!("{ROUND_SYSTEM}\n--user--\nItem {item}\n--ctx--\nround-test {item}"))
}

type Tasks = Rc<dyn Fn(&RoundSource, &KnowledgeRoundTaskOptions) -> Vec<KnowledgeRoundTask>>;
type Record = Rc<dyn Fn(usize) -> LocalBoxFuture<'static, ()>>;
/// A round task source with the step `round-test`, whose answers `{"ok": true}` are acceptable.
struct RoundSource {
    /// Items answered, in order.
    recorded: RefCell<Vec<String>>,
    listeners: Emitter<()>,
    /// Its next tasks.
    next: Tasks,
    /// Done as an answer is recorded, given how many were.
    on_record: RefCell<Option<Record>>,
    /// The item no answer is acceptable for.
    refuse: Option<&'static str>,
}
impl RoundSource {
    fn new(next: impl Fn(&RoundSource, &KnowledgeRoundTaskOptions) -> Vec<KnowledgeRoundTask> + 'static, refuse: Option<&'static str>) -> Rc<Self> {
        Rc::new(Self { recorded: RefCell::default(), listeners: Emitter::new(), next: Rc::new(next), on_record: RefCell::default(), refuse })
    }
    fn work(&self) {
        self.listeners.emit(&());
    }
    fn count(&self) -> usize {
        self.recorded.borrow().len()
    }
    fn sorted(&self) -> Vec<String> {
        let mut recorded = self.recorded.borrow().clone();
        recorded.sort();
        recorded
    }
}
fn item_of(payload: &Value) -> &str {
    payload["item"].as_str().unwrap_or_default()
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for RoundSource {
    fn step(&self) -> &str {
        "round-test"
    }
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        Ok((self.next)(self, &options))
    }
    fn validate(&self, value: &Value, payload: &Value) -> Option<String> {
        if self.refuse == Some(item_of(payload)) {
            return Some("Not acceptable.".into());
        }
        (value["ok"] != true).then(|| ROUND_SYSTEM.to_owned())
    }
    async fn record(&self, payload: &Value, _: &str) -> Result<()> {
        self.recorded.borrow_mut().push(item_of(payload).to_owned());
        let on_record = self.on_record.borrow().clone();
        if let Some(on_record) = on_record {
            on_record(self.count()).await;
        }
        Ok(())
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.listeners.on(move |()| listener()))
    }
}

/// A source that asks for the items it is given, two a round, once each; and the linking state at each ask (idle or not).
struct Asked {
    source: Rc<RoundSource>,
    calls: Rc<RefCell<Vec<KnowledgeLinkingState>>>,
    service: Rc<RefCell<Weak<KnowledgeLinkingService>>>,
}
fn asking_source(items: &'static [&'static str]) -> Asked {
    let calls: Rc<RefCell<Vec<KnowledgeLinkingState>>> = Rc::default();
    let service: Rc<RefCell<Weak<KnowledgeLinkingService>>> = Rc::default();
    let (log, linking) = (calls.clone(), service.clone());
    let next = move |source: &RoundSource, _: &KnowledgeRoundTaskOptions| {
        let state = linking.borrow().upgrade().unwrap().status();
        log.borrow_mut().push(state);
        items.iter().filter(|item| !source.recorded.borrow().iter().any(|done| done == *item)).take(2).map(|item| round_task(item)).collect()
    };
    Asked { source: RoundSource::new(next, None), calls, service }
}
impl Asked {
    fn harness(&self, graph: &Rc<FakeView>) -> Harness {
        let h = harness(Setup { extra: graph.rounds(vec![self.source.clone()]), ..Default::default() });
        self.service.replace(Rc::downgrade(&h.service));
        h
    }
    async fn recorded(&self, h: &Harness, count: usize) {
        let source = self.source.clone();
        h.until(move |_| source.count() >= count).await;
    }
    fn only_while_idle(&self) -> bool {
        self.calls.borrow().iter().all(|state| *state == KnowledgeLinkingState::Idle)
    }
}

/// answers a source's capped tasks in the idle rounds only, round after round until none is left, counts their tokens, and asks each item once
#[rt::test]
async fn a_sources_tasks_are_answered_in_idle_rounds_until_none_is_left() {
    let graph = FakeView::new();
    let round = asking_source(&["v", "w", "x", "y", "z"]);
    let h = round.harness(&graph);
    graph.ready(&ids(2));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    // New work while a save waits: no round yet.
    round.source.work();
    flush_async_rounds(20).await;
    assert_eq!(round.calls.borrow().len(), 0, "no round while entries wait to be linked");
    h.debounce().await;
    h.ran_ok(1).await;
    // The source's own cap is 2 a round: a round that ran to its end with answers is followed by the next, until the source has nothing left (then no round starts).
    round.recorded(&h, 5).await;
    h.service.pair_checks_idle().await;
    assert_eq!(round.source.sorted(), ["v", "w", "x", "y", "z"]);
    assert!(!round.calls.borrow().is_empty() && round.only_while_idle(), "{:?}", round.calls.borrow());
    assert_eq!(h.rounds(), 3, "three rounds: 2 + 2 + 1");
    let state = h.state().await;
    let run_tokens: i64 = state.recent_runs.iter().map(|run| run.tokens_in).sum();
    assert!(state.tokens.total.in_ > run_tokens, "the round's chats count");
    // More work: nothing is asked again.
    round.source.work();
    flush_async_rounds(20).await;
    h.service.pair_checks_idle().await;
    assert_eq!(h.inputs_of("round-test").len(), 5, "each item once");
    stop_all().await;
}

/// a save during the rounds: linking goes first, and the rounds go on once it is idle again
#[rt::test]
async fn a_save_during_the_rounds_is_linked_first() {
    let graph = FakeView::new();
    let round = asking_source(&["v", "w", "x", "y", "z"]);
    let h = round.harness(&graph);
    graph.ready(&ids(3));
    // An entry is saved while the first round runs (as its first answer is recorded).
    let saving = h.clone();
    round.source.on_record.replace(Some(Rc::new(move |count| {
        let h = saving.clone();
        Box::pin(async move {
            if count == 1 {
                h.save(&id(3), &format!("body of {}", id(3))).await;
            }
        })
    })));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    round.recorded(&h, 1).await;
    h.service.pair_checks_idle().await;
    assert_eq!(round.source.sorted(), ["v", "w"], "the round in progress runs to its end; the next waits for linking");
    h.debounce().await;
    h.ran_ok(2).await;
    round.recorded(&h, 5).await;
    h.service.pair_checks_idle().await;
    assert!(round.only_while_idle(), "{:?}", round.calls.borrow());
    assert_eq!(h.inputs_of("round-test").len(), 5, "each item once");
    round.source.on_record.replace(None);
    stop_all().await;
}

/// Concept merges that only hand out candidates and keep the checks.
struct CheckedMerges {
    concepts: Rc<[Rc<GraphConcept>]>,
    set: Rc<ConceptVectorSet>,
    checks: RefCell<Vec<KnowledgeConceptMergeCheck>>,
}
#[async_trait(?Send)]
impl ConceptCheckMerges for CheckedMerges {
    fn check_state(&self) -> Option<ConceptCheckState> {
        Some(ConceptCheckState {
            concepts: self.concepts.clone(),
            edges: None,
            set: self.set.clone(),
            thresholds: ConceptMergeThresholds { merge: 0.91, similar: 0.93, contained: None },
            rejected: Vec::new(),
            checks: self.checks.borrow().clone(),
            canonical: Rc::new(str::to_owned),
        })
    }
    async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()> {
        self.checks.borrow_mut().push(check);
        Ok(())
    }
    fn on_planned(&self, _: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// concept checks: more candidate pairs than a round takes are asked round after round until none is left
#[rt::test]
async fn concept_checks_are_asked_round_after_round() {
    let graph = FakeView::new();
    // Three same-type pairs a name guard refused, close enough to ask about; one a round.
    let unit = |at: usize, cos: f64| -> Rc<[f32]> {
        let mut v = [0.0f32; 16];
        v[at] = cos as f32;
        v[at + 1] = (1.0 - cos * cos).sqrt() as f32;
        Rc::new(v)
    };
    let mut concepts = Vec::new();
    let mut vectors = IndexMap::new();
    let pairs = [
        ["48-hour account warm-up", "Warm up the account for 48 hours before posting"],
        ["Proxy risk check", "Check proxy fraud score on IPQualityScore and Scamalytics"],
        ["US App Store download and warm-up", "US App Store download plus warm-up"],
    ];
    for (i, names) in pairs.into_iter().enumerate() {
        for (j, name) in names.into_iter().enumerate() {
            let id = format!("tactic-{i}{j}");
            concepts.push(Rc::new(GraphConcept {
                concept: KnowledgeConcept { concept_ref: concept("Tactic", &id, name), confidence: 0.9, ..Default::default() },
                entry_ids: vec![format!("ke_{i}")],
                merge: None,
            }));
            vectors.insert(id, unit(i * 3, if j == 0 { 1.0 } else { 0.99 }));
        }
    }
    let merges = Rc::new(CheckedMerges {
        concepts: concepts.into(),
        set: Rc::new(ConceptVectorSet { model_id: "fake/model".into(), vectors: Rc::new(vectors) }),
        checks: RefCell::default(),
    });
    let concept_checks = Rc::new(ConceptMergeCheckSource::new(ConceptMergeCheckSourceOptions {
        merges: merges.clone(),
        entry: Rc::new(|_| Box::pin(async { Ok(None) })),
        bars: Some(Rc::new(|_| Some(ConceptCheckBars { shared_entry: 0.96, alone: 0.975, alike_names: None, anchored: None }))),
        limit: Some(1),
        now: None,
        pause: Some(Rc::new(|| Box::pin(async {}))),
    }));
    let h = harness(Setup { extra: graph.rounds(vec![concept_checks]), ..Default::default() });
    graph.ready(&ids(2));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    let checked = merges.clone();
    h.until(move |_| checked.checks.borrow().len() >= 3).await;
    h.service.pair_checks_idle().await;
    let mut names: Vec<String> = merges.checks.borrow().iter().map(|check| check.name_a.clone()).collect();
    names.sort();
    assert_eq!(names, ["48-hour account warm-up", "Proxy risk check", "US App Store download and warm-up"]);
    assert_eq!(h.inputs_of("concept-check").len(), 3, "each pair once");
    stop_all().await;
}

fn asked_for(h: &Harness, item: &str) -> usize {
    h.inputs().iter().filter(|input| input.input == format!("Item {item}")).count()
}
/// `options?.skip?.(task)`.
fn skipped(options: &KnowledgeRoundTaskOptions, task: &KnowledgeRoundTask) -> bool {
    options.skip.as_ref().is_some_and(|skip| skip(task))
}

/// an answer that changes nothing (the source asks the same item again) is not asked again before the next graph load
#[rt::test]
async fn an_answer_that_changes_nothing_is_not_asked_again() {
    let graph = FakeView::new();
    let calls = Cell::new(0);
    // A source whose answers are not kept (a read-only file): it offers the same item every time, for a few rounds at most here (without the rule, each would ask it
    // again).
    let source = RoundSource::new(
        move |_, options| {
            calls.set(calls.get() + 1);
            let task = round_task("same");
            if calls.get() > 5 || skipped(options, &task) { Vec::new() } else { vec![task] }
        },
        None,
    );
    let h = harness(Setup { extra: graph.rounds(vec![source.clone()]), ..Default::default() });
    graph.ready(&ids(2));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    h.debounce().await;
    h.ran_ok(1).await;
    h.until(|h| asked_for(h, "same") > 0).await;
    h.service.pair_checks_idle().await;
    source.work();
    flush_async_rounds(20).await;
    h.service.pair_checks_idle().await;
    assert_eq!(asked_for(&h, "same"), 1);
    stop_all().await;
}

/// an item no chat answers acceptably cannot sink its round, and after three rounds it is never asked again
#[rt::test]
async fn an_item_no_chat_answers_acceptably_is_given_up_on() {
    let graph = FakeView::new();
    // No answer to "bad" is ever acceptable.
    let source = RoundSource::new(
        |source, options| {
            let items = ["bad", "good"].into_iter().filter(|item| !source.recorded.borrow().iter().any(|done| done == item));
            items.map(round_task).filter(|task| !skipped(options, task)).collect()
        },
        Some("bad"),
    );
    let h = harness(Setup { extra: graph.rounds(vec![source.clone()]), ..Default::default() });
    graph.ready(&ids(2));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    source.work();
    h.debounce().await;
    h.ran_ok(1).await;
    let answered = source.clone();
    h.until(move |_| answered.recorded.borrow().iter().any(|item| item == "good")).await;
    h.service.pair_checks_idle().await;
    let file = knowledge_pair_checks_path(h.appdir.path(), None);
    let attempts = async || {
        h.service.pair_checks.flush().await;
        let written = read_json(&file);
        written["attempts"].as_array().unwrap().iter().map(|a| (a["label"].as_str().unwrap().to_owned(), a["failures"].as_i64().unwrap())).collect::<Vec<_>>()
    };
    // Each round, two chats gave up on it (each refused MAX_REFUSALS times), then it was out of the round: a third chat answered the rest instead of failing the round's
    // pool (3 chats in a row giving up). The first round answered "good", so the next followed on its own and asked "bad" alone; it answered nothing, so no round
    // followed it.
    assert_eq!(asked_for(&h, "bad") as i64, 2 * 2 * MAX_REFUSALS);
    assert_eq!(attempts().await, [("round-test bad".to_owned(), 2)]);
    assert!(!h.service.pair_checks.gave_up(&round_task_key("bad")), "two failed rounds");
    source.work();
    h.until(|h| h.service.pair_checks.gave_up(&round_task_key("bad"))).await;
    h.service.pair_checks_idle().await;
    let asked = asked_for(&h, "bad");
    source.work();
    flush_async_rounds(50).await;
    h.service.pair_checks_idle().await;
    assert_eq!(asked_for(&h, "bad"), asked, "never asked again");
    assert_eq!(*source.recorded.borrow(), ["good"]);
    assert_eq!(attempts().await, [("round-test bad".to_owned(), 3)]);
    stop_all().await;
}

/// an answer still being recorded when its round ends is recorded once, not again by the round's harvest
#[rt::test]
async fn an_answer_still_being_recorded_when_its_round_ends_is_recorded_once() {
    let graph = FakeView::new();
    let source = RoundSource::new(|source, _| if source.count() > 0 { Vec::new() } else { vec![round_task("slow")] }, None);
    let gate: Deferred<()> = Deferred::new();
    let recording: Deferred<()> = Deferred::new();
    let (wait, started) = (gate.promise(), recording.clone());
    source.on_record.replace(Some(Rc::new(move |count| {
        let (wait, started) = (wait.clone(), started.clone());
        Box::pin(async move {
            if count == 1 {
                started.resolve(());
                wait.await; // a slow write: the round ends meanwhile (this was its last task)
            }
        })
    })));
    let h = harness(Setup { extra: graph.rounds(vec![source.clone()]), ..Default::default() });
    graph.ready(&ids(2));
    h.service.start().await.unwrap();
    h.save_all(&ids(2)).await;
    source.work(); // the source has work: a round once linking is idle
    h.debounce().await;
    h.ran_ok(1).await;
    recording.promise().await;
    // The round's chats end and its inbox is harvested while the answer is still being recorded.
    flush_async_rounds(50).await;
    assert_eq!(*source.recorded.borrow(), ["slow"], "the harvest waits for the recording instead of recording the answer again");
    gate.resolve(());
    h.service.pair_checks_idle().await;
    assert_eq!(*source.recorded.borrow(), ["slow"]);
    stop_all().await;
}
