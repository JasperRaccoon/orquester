//! Port of apps/daemon/src/knowledge/service.test.ts
//!
//! `KnowledgeService` lifecycle and seams: nothing opens while the plugin is off; the first switch-on opens the knowledge base and builds and starts linking with its
//! store and graph; switching off releases the embedder and gates the routes (linking pauses itself); a knowledge base that cannot open answers cleanly and is
//! retried; a linking module that cannot be built or started leaves linking paused; the worker routes take the worker from the stamped principal only; the profile
//! cache behind the collection views. Stop is idempotent and stops linking first. The scripted linking and the harness are the other service tests' too.
use super::super::settings::KnowledgeSettingsAccount;
use super::super::test_fakes::{FakeEmbedders, FakeKnowledgePlugins, FakeRuntime, fake_embedders};
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{
    KnowledgeSaveRequest, KnowledgeSaveResponse, KnowledgeSearchResponse, KnowledgeSessionOwner, KnowledgeTokenCount, KnowledgeTokens, knowledge_routes,
    with_knowledge_graph,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::{AgentPrincipal, CallerPrincipal};
use orq_config_3::config_pkg::session_profiles::{SessionProfileManifestRecord, SessionProfileSettingsRecord};
use orq_config_3::config_pkg::{knowledge_graph_plugin_dir, knowledge_mykg_dir, knowledge_mykg_input_dir};
use orq_knowledge_linking_1::knowledge::linking::testing::{FAKE_RUNTIME, FakeWorkerPort, FakeWorkerPortOptions};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChangeKind, KnowledgePairCheckVerdict};
use orq_knowledge_search_1::knowledge::search::fake_vector_index::FakeVectorIndex;
use orq_knowledge_search_1::knowledge::search::graph::ConceptMergeOverlay;
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeStore, edge, load_graph, node, silent_logger};
use orq_knowledge_linking_2::knowledge::linking::service::KnowledgeLinkingOptions;
use orq_session_profiles_1::session_profiles::store::{StoredSessionProfile, StoredSessionProfileList};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::events::Emitter;
use rt::fs::{stat, symlink, write_file};
use rt::json::Value;
use rt::testing::{TempDir, temp_dir, write as put};

const CHECKED_AT: &str = "2026-10-27T10:00:00.000Z";

/// What [`Module`] runs when linking starts.
pub(super) type Start = Rc<dyn Fn(KnowledgeLinkingFactoryPorts) -> LocalBoxFuture<'static, Result<()>>>;

/// Pair checks a test sets; [`record`](Self::record) tells the listeners.
#[derive(Default)]
struct Checks {
    checks: RefCell<Vec<KnowledgePairCheck>>,
    changed: Emitter<()>,
}
impl Checks {
    fn record(&self, checks: Vec<KnowledgePairCheck>) {
        self.checks.replace(checks);
        self.changed.emit(&());
    }
}
impl KnowledgePairChecksPort for Checks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.checks.borrow().clone()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        self.checks.borrow().iter().find(|check| check.a == a && check.b == b).cloned()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
}

/// A linking module that records what the service does with it: what it is configured to answer, and what it saw. By default it starts at once, checked no pair,
/// queued nothing and has no worker.
#[derive(Default)]
pub(super) struct Module {
    start: Option<Start>,
    checks: Rc<Checks>,
    queued: RefCell<IndexSet<String>>,
    snapshot: KnowledgeLinkingSnapshot,
    rebuild_estimate: KnowledgeRebuildEstimate,
    /// The run whose worker chats are active.
    worker_run: Option<&'static str>,
    log: RefCell<Vec<String>>,
    pub(super) ports: RefCell<Vec<KnowledgeLinkingFactoryPorts>>,
    changes: RefCell<Vec<KnowledgeEntryChange>>,
}
impl Module {
    pub(super) fn starting(start: Start) -> Rc<Self> {
        Rc::new(Self { start: Some(start), ..Self::default() })
    }
    pub(super) fn factory(self: &Rc<Self>) -> KnowledgeLinkingFactory {
        let module = self.clone();
        Rc::new(move |ports| {
            module.ports.borrow_mut().push(ports.clone());
            let n = module.ports.borrow().len();
            module.log(format!("build {n}"));
            Ok(Rc::new(FakeLinking { module: module.clone(), n, ports, events: KnowledgeLinkingEvents::default() }))
        })
    }
    fn log(&self, line: String) {
        self.log.borrow_mut().push(line);
    }
    fn logged(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

struct FakeLinking {
    module: Rc<Module>,
    n: usize,
    ports: KnowledgeLinkingFactoryPorts,
    events: KnowledgeLinkingEvents,
}
impl KnowledgeLinkingPort for FakeLinking {
    fn status(&self) -> KnowledgeLinkingState {
        KnowledgeLinkingState::Idle
    }
    fn entries_changed(&self, change: &KnowledgeEntryChange) {
        self.module.changes.borrow_mut().push(change.clone());
    }
}
#[async_trait(?Send)]
impl KnowledgeLinkingRouteService for FakeLinking {
    fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        self.module.snapshot.clone()
    }
    async fn rebuild(&self) -> Result<()> {
        Ok(())
    }
    async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        Ok(self.module.rebuild_estimate.clone())
    }
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        matches!(owner, Some(SessionOwner::KnowledgeIndexer(owner)) if Some(owner.run_id.as_str()) == self.module.worker_run)
    }
    async fn worker_next(&self, session_id: &str, _signal: Option<AbortSignal>, _task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        self.module.log(format!("next {session_id}"));
        Ok(KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunFinished })
    }
    async fn worker_submit(&self, _: &str, _: &str, _: &str, _: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        Ok(KnowledgeWorkerSubmitResponse::Refused { error: "x".to_owned() })
    }
}
#[async_trait(?Send)]
impl KnowledgeLinking for FakeLinking {
    async fn start(&self) -> Result<()> {
        self.module.log(format!("start {}", self.n));
        match &self.module.start {
            Some(start) => start(self.ports.clone()).await,
            None => Ok(()),
        }
    }
    async fn stop(&self) -> Result<()> {
        self.module.log(format!("stop {}", self.n));
        Ok(())
    }
    fn events(&self) -> &KnowledgeLinkingEvents {
        &self.events
    }
    fn gap_queued(&self) -> IndexSet<String> {
        self.module.queued.borrow().clone()
    }
    fn pair_checks(&self) -> Rc<dyn KnowledgePairChecksPort> {
        self.module.checks.clone()
    }
}

/// Linking with a run history, one recorded check, one queued gap and worker chats of the run `kr_1`.
fn recording_linking(start: Option<Start>) -> Rc<Module> {
    let check = KnowledgePairCheck {
        a: "ke_aaaaaaaaaaaa".to_owned(),
        b: "ke_bbbbbbbbbbbb".to_owned(),
        verdict: KnowledgePairCheckVerdict::Contradicts,
        note: Some("48 h vs 72 h".to_owned()),
        checked_at: CHECKED_AT.to_owned(),
    };
    Rc::new(Module {
        start,
        checks: Rc::new(Checks { checks: RefCell::new(vec![check]), ..Checks::default() }),
        queued: RefCell::new(IndexSet::from(["ke_aaaaaaaaaaaa".to_owned()])),
        snapshot: KnowledgeLinkingSnapshot { tokens: TOKENS, ..KnowledgeLinkingSnapshot::default() },
        rebuild_estimate: KnowledgeRebuildEstimate { entries: 7, tasks: 12 },
        worker_run: Some("kr_1"),
        ..Module::default()
    })
}
const TOKENS: KnowledgeTokens = KnowledgeTokens { week: KnowledgeTokenCount { r#in: 1, out: 2 }, total: KnowledgeTokenCount { r#in: 3, out: 4 } };

/// No agent account.
struct NoAccounts;
impl KnowledgeSettingsAccounts for NoAccounts {
    fn accounts(&self) -> Vec<KnowledgeSettingsAccount> {
        Vec::new()
    }
}

/// The Agent Profiles there are now.
#[derive(Default)]
struct Profiles(RefCell<Vec<StoredSessionProfile>>);
#[async_trait(?Send)]
impl SessionProfileReader for Profiles {
    async fn list(&self) -> Result<StoredSessionProfileList> {
        Ok(StoredSessionProfileList { profiles: self.0.borrow().clone(), errors: Vec::new() })
    }
    async fn read(&self, _profile_id: &str) -> Result<StoredSessionProfile> {
        self.0.borrow().first().cloned().ok_or_else(|| Error::new("no profiles"))
    }
}

/// Every published event: channel, type, payload.
#[derive(Default)]
struct Published(RefCell<Vec<(String, String, Value)>>);
impl KnowledgePublisher for Published {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push((channel.to_owned(), r#type.to_owned(), payload));
    }
}

/// The service over fakes in a temp appdir, and its routes on an app.
pub(super) struct Harness {
    pub(super) appdir: String,
    plugins: Rc<FakeKnowledgePlugins>,
    runtime: Rc<FakeRuntime>,
    embedders: Rc<FakeEmbedders>,
    pub(super) knowledge: Rc<KnowledgeService>,
    app: Fastify,
    events: Rc<Published>,
    pushes: Rc<Cell<usize>>,
    _dir: TempDir,
}
impl Harness {
    pub(super) fn new(enabled: bool, over: impl FnOnce(&mut KnowledgeServiceOptions)) -> Self {
        Self::on(temp_dir("kg-service-"), enabled, KnowledgeRoutesMode::Local, over)
    }
    /// Over the graphs already in `dir`.
    pub(super) fn on(dir: TempDir, enabled: bool, mode: KnowledgeRoutesMode, over: impl FnOnce(&mut KnowledgeServiceOptions)) -> Self {
        let appdir = dir.path().to_owned();
        let plugins = FakeKnowledgePlugins::new(enabled);
        let runtime = FakeRuntime::new();
        runtime.set(Some(FAKE_RUNTIME.clone()));
        let (embedders, events, pushes) = (fake_embedders(), Rc::new(Published::default()), Rc::new(Cell::new(0)));
        let pushed = pushes.clone();
        let mut options = KnowledgeServiceOptions {
            tools_changed: Some(Rc::new(move || pushed.set(pushed.get() + 1))),
            runtime: Some(runtime.clone()),
            embedders: Some(embedders.factory()),
            logger: Some(silent_logger()),
            ..KnowledgeServiceOptions::new(
                appdir.clone(),
                plugins.clone(),
                Rc::new(NoAccounts),
                Rc::new(|_| None),
                Rc::new(Profiles::default()),
                events.clone(),
            )
        };
        over(&mut options);
        let knowledge = KnowledgeService::new(options);
        let app = Fastify::default();
        // The principal hook's part: an in-chat call is stamped with its chat (here from a test header).
        app.decorate_request("principal");
        app.on_request(|request, _reply| {
            if let Some(agent) = request.header("x-test-agent") {
                request.set("principal", CallerPrincipal::Agent(AgentPrincipal { thread_id: agent.to_owned(), ..AgentPrincipal::default() }));
            }
            async { Ok(()) }
        });
        knowledge.register_routes(&app, mode);
        Self { appdir, plugins, runtime, embedders, knowledge, app, events, pushes, _dir: dir }
    }
    pub(super) async fn start(&self) {
        self.knowledge.start().await;
        self.knowledge.settled().await;
    }
    pub(super) async fn send(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    pub(super) async fn get(&self, url: impl Into<String>) -> InjectResponse {
        self.send(Inject::get(url)).await
    }
    async fn post(&self, url: impl Into<String>, payload: Value) -> InjectResponse {
        self.send(Inject::post(url).json(&payload)).await
    }
    pub(super) async fn delete(&self, url: impl Into<String>) -> InjectResponse {
        self.send(Inject::delete(url)).await
    }
    pub(super) async fn status(&self) -> KnowledgeStatus {
        ok(&self.get(knowledge_routes::STATUS).await)
    }
    /// The graphs the list answers: their names, and whether each could not be opened.
    async fn graphs(&self) -> Vec<(String, bool)> {
        let listed: KnowledgeGraphsResponse = ok(&self.get(knowledge_routes::GRAPHS).await);
        listed.graphs.into_iter().map(|graph| (graph.info.name, graph.error.is_some())).collect()
    }
    /// The payloads published as `type` on the knowledge channel.
    fn published(&self, r#type: &str) -> Vec<Value> {
        let events = self.events.0.borrow();
        events.iter().filter(|(channel, kind, _)| channel == KNOWLEDGE_CHANNEL && kind == r#type).map(|(_, _, payload)| payload.clone()).collect()
    }
    pub(super) fn statuses(&self) -> Vec<KnowledgeStatus> {
        self.published(KNOWLEDGE_STATUS_EVENT).into_iter().map(|payload| json::from_value(payload).unwrap()).collect()
    }
    /// How many `knowledge.changed` said that the graph changed.
    pub(super) fn graph_changes(&self) -> usize {
        self.published(KNOWLEDGE_CHANGED_EVENT).iter().filter(|payload| payload["graph"] == true).count()
    }
    fn collection_changes(&self) -> usize {
        self.published(KNOWLEDGE_CHANGED_EVENT).iter().filter(|payload| payload["collections"] == true).count()
    }
    pub(super) fn emit_linking_status(&self) {
        self.knowledge.linking(None).unwrap().events().status.emit(&());
    }
    pub(super) async fn close(self) {
        self.app.close().await.unwrap();
        self.knowledge.stop().await;
    }
}

#[track_caller]
pub(super) fn ok<T: serde::de::DeserializeOwned>(response: &InjectResponse) -> T {
    assert_eq!(response.status_code, 200, "{}", response.body());
    response.json_as().unwrap()
}

/// The refusal's message.
#[track_caller]
fn refusal(response: &InjectResponse, status: i64, code: &str) -> String {
    assert_eq!(response.status_code, status, "{}", response.body());
    let body = response.json().unwrap();
    assert_eq!(body["code"], code);
    body["message"].as_str().unwrap().to_owned()
}

/// Why linking is paused, and the message.
#[track_caller]
fn paused(state: &KnowledgeLinkingState) -> (KnowledgePauseReason, String) {
    match state {
        KnowledgeLinkingState::Paused { reason, message, .. } => (*reason, message.clone()),
        other => panic!("not paused: {other:?}"),
    }
}

fn file(entry_id: &str) -> String {
    format!("{entry_id}.md")
}

fn at<T: ?Sized>(value: &Rc<T>) -> *const () {
    Rc::as_ptr(value).cast()
}

/// A second graph on disk, before the service reads them.
async fn graph_on_disk(appdir: &str, name: &str) -> KnowledgeGraphEntry {
    let options = KnowledgeGraphRegistryOptions { appdir: appdir.to_owned(), now: None, logger: Some(silent_logger()) };
    let registry = KnowledgeGraphRegistry::open(options).await.unwrap();
    registry.create(CreateKnowledgeGraphRequest { name: name.to_owned(), ..Default::default() }).await.unwrap()
}

/// The graph file an export of `graph_dir`, a graph called `name`, writes.
async fn export_from(appdir: &str, graph_dir: String, name: &str) -> String {
    let path = join(&[appdir, "exported.orquester-graph.zip"]);
    write_graph_file(WriteGraphFileOptions {
        path: path.clone(),
        appdir: appdir.to_owned(),
        graph_dir,
        graph: WriteGraphFileGraph {
            name: name.to_owned(),
            description: String::new(),
            subject: String::new(),
            prompts: KnowledgeGraphPrompts::Neutral,
            lineage_id: None,
            source_lineage_id: None,
        },
        concepts: 0,
        mykg_version: None,
        exclusive: Rc::new(|task| task),
        max_bytes: 1024 * 1024,
        now: Date::parse("2026-12-03T10:00:00.000Z"),
    })
    .await
    .unwrap();
    path
}

/// with the plugin off nothing opens: no store directory, no embedder, no linking; data routes 409, settings and status answer
#[rt::test]
async fn with_the_plugin_off_nothing_opens() {
    let linking = recording_linking(None);
    let h = Harness::new(false, |over| over.linking = Some(linking.factory()));
    h.start().await;
    let missing = stat(&knowledge_graph_plugin_dir(&h.appdir)).await.unwrap_err();
    assert_eq!(missing.code(), Some("ENOENT"));
    assert_eq!(h.embedders.made.borrow().len(), 0);
    assert!(linking.logged().is_empty());
    refusal(&h.post(knowledge_routes::SEARCH, json!({ "query": "x" })).await, 409, "KNOWLEDGE_DISABLED");
    assert_eq!(h.get(knowledge_routes::COLLECTIONS).await.status_code, 409);
    assert_eq!(h.get(knowledge_routes::SETTINGS).await.status_code, 200);
    let status = h.status().await;
    assert!(!status.enabled);
    assert!(status.installed);
    assert_eq!(paused(&status.linking).0, KnowledgePauseReason::PluginOff);
    assert_eq!(status.entries, 0);
    h.close().await;
}

/// the first switch-on opens the knowledge base and builds and starts linking on its store and graph; switching off releases the embedder; on again serves without
/// reopening
#[rt::test]
async fn the_first_switch_on_opens_the_knowledge_base() {
    let linking = recording_linking(None);
    let h = Harness::new(false, |over| over.linking = Some(linking.factory()));
    h.knowledge.start().await;
    assert!(h.knowledge.pair_checks(None).all().is_empty(), "no pair checks before the knowledge base opens");
    assert_eq!(h.knowledge.gap_queued(None).len(), 0);
    h.plugins.set(true);
    h.knowledge.settled().await;
    assert_eq!(linking.logged(), ["build 1", "start 1"]);
    assert_eq!(at(&h.knowledge.pair_checks(None)), at(&linking.checks), "insights read linking's pair checks");
    assert_eq!(h.knowledge.gap_queued(None), IndexSet::from(["ke_aaaaaaaaaaaa".to_owned()]));
    assert_eq!(h.pushes.get(), 1, "switching on pushes the manifests");
    assert_eq!(h.embedders.made.borrow().len(), 1);
    let ports = linking.ports.borrow()[0].clone();
    assert_eq!(at(&ports.runtime), at(&h.runtime));
    assert_eq!(at(&ports.settings), at(&h.knowledge.settings));
    assert!(KnowledgeEntryMirror::mykg_input_dir(&*ports.store).starts_with(&h.appdir));

    // Store changes reach linking; the status follows, with linking's run history.
    let request = json!({
        "entries": [{ "body": "Budget caps while a campaign learns.", "collections": ["Ads"] }],
        "newCollections": [{ "name": "Ads", "description": "Paid." }],
    });
    let saved: KnowledgeSaveResponse = ok(&h.post(knowledge_routes::SAVE, request).await);
    assert_eq!(linking.changes.borrow().iter().map(|change| change.kind).collect::<Vec<_>>(), [KnowledgeEntryChangeKind::Added]);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), 2, "the new collection pushed the manifests");
    let status = h.statuses().pop().unwrap();
    assert_eq!((status.entries, status.collections), (1, 1));
    assert_eq!(status.tokens, TOKENS, "the run history is linking's");
    assert_eq!(h.get(knowledge_routes::REBUILD_ESTIMATE).await.json().unwrap(), json!({ "entries": 7, "tasks": 12 }));

    // A graph load announced by linking (counts moved) → knowledge.changed {graph: true}.
    load_graph(&ports.graph, &[json!({ "id": "tactic-x", "name": "X", "type": "Tactic", "source_files": [] })], &[]).await.unwrap();
    h.emit_linking_status();
    h.knowledge.settled().await;
    let before = h.graph_changes();
    assert!(before > 0);
    // A run that reloads a graph of the same size (an edited entry re-linked) still announces it.
    load_graph(&ports.graph, &[json!({ "id": "tactic-y", "name": "Y", "type": "Tactic", "source_files": [] })], &[]).await.unwrap();
    h.emit_linking_status();
    h.knowledge.settled().await;
    assert_eq!(h.graph_changes(), before + 1, "a reload of the same size is announced");
    h.emit_linking_status();
    h.knowledge.settled().await;
    assert_eq!(h.graph_changes(), before + 1, "a status move without a reload is not");
    // A run's verdict on its entries (linked / failed) reaches the UI's entry lists and panels.
    let entry_id = saved.results[0].entry_id.clone();
    ports.store.set_link_state(&[entry_id.clone()], KnowledgeLinkState::Linked).await.unwrap();
    h.knowledge.settled().await;
    let changed = h.published(KNOWLEDGE_CHANGED_EVENT);
    assert!(changed.iter().any(|payload| payload["entryIds"] == json!([entry_id])), "link states moved → knowledge.changed {{entryIds}}");
    // An entry a run could not link is counted in the status, which is published again.
    assert_eq!(h.knowledge.status(None).failed_entries, 0);
    let before = h.statuses().len();
    ports.store.set_link_state(&[entry_id], KnowledgeLinkState::Failed).await.unwrap();
    h.knowledge.settled().await;
    assert_eq!(h.knowledge.status(None).failed_entries, 1);
    assert!(h.statuses().len() > before, "a link-state move publishes knowledge.status");
    assert_eq!(h.statuses().pop().unwrap().failed_entries, 1);

    h.plugins.set(false);
    h.knowledge.settled().await;
    assert_eq!(h.embedders.released.get(), 1, "the model is released at once");
    assert_eq!(h.pushes.get(), 3);
    assert_eq!(linking.logged(), ["build 1", "start 1"], "linking follows the switch itself (it pauses); it is not rebuilt");
    refusal(&h.post(knowledge_routes::SEARCH, json!({ "query": "budget" })).await, 409, "KNOWLEDGE_DISABLED");

    h.plugins.set(true);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), 4);
    assert_eq!(linking.logged(), ["build 1", "start 1"]);
    assert_eq!(h.embedders.made.borrow().len(), 1, "the same knowledge base, not reopened");
    let hits: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, json!({ "query": "budget" })).await);
    assert_eq!(hits.hits.len(), 1);

    h.knowledge.stop().await;
    h.knowledge.stop().await;
    assert_eq!(linking.logged(), ["build 1", "start 1", "stop 1"], "stop stops linking once");
    assert_eq!(h.embedders.disposed.get(), 1);
    h.close().await;
}

/// What clients are told, and in what order, as the TypeScript daemon tells it: linking looks again a few microtasks after it started, which is a status of its own,
/// and an opened graph is answered only after that one. (Not a TS test: the sequences are the TS service's, over the same fakes.)
#[rt::test]
async fn every_turn_with_a_status_publishes_its_own() {
    let h = Harness::new(false, |over| {
        let (appdir, publisher) = (over.appdir.clone(), over.publisher.clone());
        over.tools_changed = Some(Rc::new(move || publisher.publish("", "TOOLS", Value::Null)));
        over.linking = Some(Rc::new(move |ports: KnowledgeLinkingFactoryPorts| {
            let clock = FakeClock::starting_at("2026-10-24T09:00:00.000Z");
            let workers = FakeWorkerPort::new(Vec::new(), Rc::new(Date::now), FakeWorkerPortOptions::default());
            Ok(KnowledgeLinkingService::new(KnowledgeLinkingOptions {
                graph_dir: Some(ports.graph_dir),
                turn: Some(ports.turn),
                system_prompt_for: ports.system_prompt_for,
                graph_view: Some(ports.graph_view),
                round_tasks: ports.round_tasks,
                ..KnowledgeLinkingOptions::new(appdir.clone(), ports.runtime, ports.settings, ports.store, ports.graph, workers, clock)
            }))
        }));
    });
    h.runtime.set(None);
    // The events since the last look, without their `knowledge.`.
    let told = async || {
        h.knowledge.settled().await;
        rt::promise::after_microtasks(20).await;
        h.events.0.take().into_iter().map(|(_, r#type, _)| r#type.replace("knowledge.", "")).collect::<Vec<_>>().join(" ")
    };
    h.start().await;
    assert_eq!(told().await, "");
    h.plugins.set(true);
    assert_eq!(told().await, "status status status status TOOLS");
    let request = CreateKnowledgeGraphRequest { name: "Second".to_owned(), ..Default::default() };
    let second = h.knowledge.create_graph(request).await.unwrap().info.id;
    assert_eq!(told().await, "graph-status graph-status graph-status graphs TOOLS status graph-status");
    h.knowledge.delete_graph(&second).await.unwrap();
    assert_eq!(told().await, "graphs TOOLS status");
    for on in [false, true] {
        h.plugins.set(on);
        assert_eq!(told().await, "status TOOLS status");
    }
    h.close().await;
}

/// the status says whether the embedding model is installed and loadable
#[rt::test]
async fn the_status_says_whether_the_embedding_model_is_installed_and_loadable() {
    let h = Harness::new(true, |_| {});
    h.start().await;
    assert_eq!(h.knowledge.status(None).embedding_model_ready, Some(true));
    assert_eq!(h.status().await.embedding_model_ready, Some(true));

    // An install from before a model change: myKG links, the model still has to be fetched.
    h.runtime.set(Some(KnowledgeRuntime { embedding_model_ready: Some(false), ..FAKE_RUNTIME.clone() }));
    h.knowledge.settled().await;
    assert!(h.knowledge.status(None).installed);
    assert_eq!(h.knowledge.status(None).embedding_model_ready, Some(false));
    assert_eq!(h.statuses().pop().unwrap().embedding_model_ready, Some(false), "a runtime change publishes it");

    h.runtime.set(None);
    assert_eq!(h.knowledge.status(None).embedding_model_ready, Some(false));

    // Installed, but the model fails to load: not ready.
    h.runtime.set(Some(FAKE_RUNTIME.clone()));
    h.knowledge.settled().await;
    assert_eq!(h.knowledge.status(None).embedding_model_ready, Some(true));
    let embedder = h.embedders.made.borrow()[0].clone();
    embedder.fail_with.replace(Some(Error::new("the model file is corrupt")));
    assert_eq!(h.post(knowledge_routes::SEARCH, json!({ "query": "anything" })).await.status_code, 200);
    assert_eq!(h.knowledge.status(None).embedding_model_ready, Some(false));
    h.close().await;
}

/// before start a request is told the plugin is starting; start opens it
#[rt::test]
async fn before_start_a_request_is_told_the_plugin_is_starting() {
    let h = Harness::new(true, |_| {});
    refusal(&h.get(knowledge_routes::COLLECTIONS).await, 409, "KNOWLEDGE_BUSY");
    h.knowledge.start().await;
    assert_eq!(h.get(knowledge_routes::COLLECTIONS).await.status_code, 200);
    stat(&knowledge_entries_dir(&h.appdir, None)).await.unwrap();
    h.close().await;
}

/// a knowledge base that cannot open: routes answer 500 KNOWLEDGE_ERROR, the status names it, and the next request retries
#[rt::test]
async fn a_knowledge_base_that_cannot_open_is_named_and_retried() {
    let linking = recording_linking(None);
    let h = Harness::new(true, |over| over.linking = Some(linking.factory()));
    // `entries` is a file: the store cannot make its directory.
    put(&knowledge_entries_dir(&h.appdir, None), "not a directory");
    h.start().await;
    let message = refusal(&h.post(knowledge_routes::SEARCH, json!({ "query": "x" })).await, 500, "KNOWLEDGE_ERROR");
    assert!(message.contains("could not be opened"), "{message}");
    let status = h.status().await;
    assert_eq!(paused(&status.linking).0, KnowledgePauseReason::Error);
    assert!(status.last_error.is_some());
    assert!(linking.logged().is_empty(), "no linking without a store");
    // The manifest read treats it as "no collections", never a throw.
    assert!((h.knowledge.knowledge_for_session)("unknown").await.unwrap().visible_collection_names.is_empty());

    rm(&knowledge_entries_dir(&h.appdir, None), RmOptions::new()).await.unwrap();
    let retried = h.post(knowledge_routes::SEARCH, json!({ "query": "x" })).await;
    assert_eq!(retried.status_code, 200, "{}", retried.body());
    assert_eq!(linking.logged(), ["build 1", "start 1"]);
    assert_eq!(h.status().await.last_error, None);
    h.close().await;
}

/// a graph that cannot open does not keep the user from the others, nor from deleting it
#[rt::test]
async fn a_graph_that_cannot_open_does_not_keep_the_user_from_the_others() {
    let h = Harness::new(true, |_| {});
    // Two graphs on disk; the default one's `entries` is a file, so its store cannot open.
    let legal = graph_on_disk(&h.appdir, "Legal").await;
    put(&knowledge_entries_dir(&h.appdir, None), "not a directory");
    h.start().await;

    let named = |name: &str, broken: bool| (name.to_owned(), broken);
    assert_eq!(h.graphs().await, [named("Main", true), named("Legal", false)], "the list says which graph could not be opened");
    // The broken graph answers its own error; the other one works.
    let search = json!({ "query": "x" });
    assert_eq!(h.post(knowledge_routes::SEARCH, search.clone()).await.status_code, 500);
    assert_eq!(h.post(with_knowledge_graph(knowledge_routes::SEARCH, Some(&legal.info.id)), search.clone()).await.status_code, 200);
    assert_eq!(h.post(knowledge_routes::GRAPHS, json!({ "name": "Notes" })).await.status_code, 201, "a graph can still be created");
    // …and it can be deleted: the next graph is the default from then on.
    assert_eq!(h.delete(knowledge_routes::graph_item(KNOWLEDGE_ROOT_GRAPH_ID)).await.status_code, 204);
    assert_eq!(h.post(knowledge_routes::SEARCH, search).await.status_code, 200);
    assert_eq!(h.graphs().await, [named("Legal", false), named("Notes", false)]);
    h.close().await;
}

/// a graph file is refused when its documents are in a graph that could not be opened, and imported once that graph is deleted
#[rt::test]
async fn a_graph_file_is_refused_when_its_documents_are_in_a_graph_that_could_not_be_opened() {
    let h = Harness::new(true, |_| {});
    let id = "ke_aaaaaaaaaaaa";
    let hash = "ab".repeat(32);
    let entry_file = format!(
        "---\nid: {id}\ntitle: Supplier agreement\nkind: contract\nsavedAt: 2026-11-01T08:00:00.000Z\ncontentHash: {hash}\n---\nThe supplier shall deliver the service.\n"
    );
    // "Legal" holds the document, and cannot open: its myKG input folder is a file.
    let legal = graph_on_disk(&h.appdir, "Legal").await;
    let entry_in = |dir: &str| join(&[&knowledge_entries_dir(&h.appdir, Some(dir)), &file(id)]);
    put(&entry_in(&legal.dir), &entry_file);
    mkdir(&knowledge_mykg_dir(&h.appdir, Some(&legal.dir)), MkdirOptions::RECURSIVE).await.unwrap();
    write_file(&knowledge_mykg_input_dir(&h.appdir, Some(&legal.dir)), "not a directory").await.unwrap();
    // The same graph as a file, exported while it still opened.
    let source = join(&[&h.appdir, "exported-from"]);
    put(&entry_in(&source), &entry_file);
    let path = export_from(&h.appdir, source, "Legal").await;
    h.start().await;
    let here = [("Main".to_owned(), false), ("Legal".to_owned(), true)];
    assert_eq!(h.graphs().await, here);

    let error = h.knowledge.import_graph(&path, false).await.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(error.code, KnowledgeErrorCode::GraphExists);
    assert!(error.message.contains(r#"in the graph "Legal""#), "{}", error.message);
    assert_eq!(h.graphs().await, here, "nothing was imported beside it");

    assert_eq!(h.delete(knowledge_routes::graph_item(&legal.info.id)).await.status_code, 204);
    let KnowledgeGraphImportResult::Imported(done) = h.knowledge.import_graph(&path, false).await.unwrap() else { panic!("an update was offered") };
    assert_eq!((done.graph.info.name.as_str(), &done.graph.error), ("Legal", &None));
    assert_eq!(done.imported, KnowledgeGraphImported { entries: 1, collections: 0, concepts: 0 });
    h.close().await;
}

/// a graph file is refused when a graph that could not be opened cannot be read either
#[rt::test]
async fn a_graph_file_is_refused_when_a_graph_that_could_not_be_opened_cannot_be_read_either() {
    let h = Harness::new(true, |_| {});
    let legal = graph_on_disk(&h.appdir, "Legal").await;
    // A link to itself: opening the graph and listing its documents both fail.
    let entries = knowledge_entries_dir(&h.appdir, Some(&legal.dir));
    rm(&entries, RmOptions::RECURSIVE_FORCE).await.unwrap();
    symlink(&entries, &entries).await.unwrap();
    let source = join(&[&h.appdir, "exported-from"]);
    mkdir(&knowledge_entries_dir(&h.appdir, Some(&source)), MkdirOptions::RECURSIVE).await.unwrap();
    let path = export_from(&h.appdir, source, "Notes").await;
    h.start().await;

    let error = h.knowledge.import_graph(&path, false).await.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(error.code, KnowledgeErrorCode::Error);
    assert!(error.message.contains(r#"The graph "Legal" could not be read"#), "{}", error.message);
    assert_eq!(h.graphs().await, [("Main".to_owned(), false), ("Legal".to_owned(), true)], "nothing was imported beside it");
    h.close().await;
}

/// search reads linking's pair checks and queued gaps: a checked contradiction reaches insights and the entry's similar list
#[rt::test]
async fn search_reads_linkings_pair_checks_and_queued_gaps() {
    let linking = recording_linking(None);
    let h = Harness::new(false, |over| over.linking = Some(linking.factory()));
    h.knowledge.start().await;
    h.plugins.set(true);
    h.knowledge.settled().await;
    let request = json!({
        "entries": [
            { "title": "Short trials", "body": "A 3-day free trial converts best for a subscription app.", "collections": ["Apps"] },
            { "title": "Long trials", "body": "A 14-day free trial converts best for a subscription app.", "collections": ["Apps"] },
        ],
        "newCollections": [{ "name": "Apps", "description": "Apps." }],
    });
    let saved: KnowledgeSaveResponse = ok(&h.post(knowledge_routes::SAVE, request).await);
    let mut ids: Vec<String> = saved.results.into_iter().map(|result| result.entry_id).collect();
    ids.sort();
    let [a, b] = <[String; 2]>::try_from(ids).unwrap();
    // The linking module now reports a check of exactly these two.
    {
        let mut checks = linking.checks.checks.borrow_mut();
        checks[0].a = a.clone();
        checks[0].b = b.clone();
    }
    h.knowledge.settled().await;

    let insights: Value = ok(&h.get(knowledge_routes::INSIGHTS).await);
    let contradictions = insights["contradictions"].as_array().unwrap();
    assert_eq!(contradictions.len(), 1, "{insights}");
    let found = &contradictions[0];
    let mut pair = [found["a"]["id"].as_str().unwrap(), found["b"]["id"].as_str().unwrap()];
    pair.sort();
    assert_eq!(pair, [a.as_str(), b.as_str()]);
    assert_eq!((&found["source"], &found["note"]), (&json!("checked"), &json!("48 h vs 72 h")));
    let item: Value = ok(&h.get(knowledge_routes::item(&a)).await);
    let similar = item["entry"]["similar"].as_array().cloned().unwrap_or_default();
    let contradicts = |entry: &Value| entry["reasons"].as_array().unwrap().iter().any(|reason| reason["kind"] == "contradicts");
    assert!(similar.iter().any(|entry| entry["entry"]["id"] == b && contradicts(entry)), "{similar:?}");

    // The two entries are close and share no concept: a link gap, queued once linking queued both of them.
    let graph = linking.ports.borrow()[0].graph.clone();
    load_graph(&graph, &[concept("tactic-3d", "3-day free trial", &a), concept("tactic-14d", "14-day free trial", &b)], &[]).await.unwrap();
    h.knowledge.settled().await;
    let gaps = async || {
        let insights: Value = ok(&h.get(knowledge_routes::INSIGHTS).await);
        let gaps = insights["gaps"].as_array().unwrap().iter().map(|gap| {
            let mut pair = [&gap["a"]["id"], &gap["b"]["id"]].map(|id| id.as_str().unwrap().to_owned());
            pair.sort();
            (pair, gap["queued"] == true)
        });
        gaps.collect::<Vec<_>>()
    };
    let pair = [a.clone(), b.clone()];
    linking.queued.borrow_mut().insert(a);
    assert_eq!(gaps().await, [(pair.clone(), false)], "one of the two is not enough");
    linking.queued.borrow_mut().insert(b);
    assert_eq!(gaps().await, [(pair, true)]);
    h.close().await;
}

/// a linking module that cannot be built, or cannot start, leaves linking paused with the error; the data routes still serve
#[rt::test]
async fn a_linking_module_that_cannot_be_built_or_start_leaves_linking_paused() {
    let broken = Harness::new(true, |over| over.linking = Some(Rc::new(|_| Err(Error::new("no python")))));
    broken.knowledge.start().await;
    let (reason, message) = paused(&broken.knowledge.linking_status(None));
    assert_eq!(reason, KnowledgePauseReason::Error);
    assert!(message.contains("no python"), "{message}");
    assert_eq!(broken.get(knowledge_routes::COLLECTIONS).await.status_code, 200);
    let message = refusal(&broken.send(Inject::post(knowledge_routes::REBUILD)).await, 500, "KNOWLEDGE_ERROR");
    assert!(message.contains("no python"), "{message}");
    let none = broken.knowledge.pair_checks(None);
    assert!(none.all().is_empty(), "linking that could not be built checks no pairs");
    assert_eq!(none.get("ke_aaaaaaaaaaaa", "ke_bbbbbbbbbbbb"), None);
    none.on_change(Rc::new(|| panic!("never changes"))).off();
    assert_eq!(broken.knowledge.gap_queued(None).len(), 0);
    broken.close().await;

    let failing = recording_linking(Some(Rc::new(|_| Box::pin(async { Err(Error::new("state.json is unreadable")) }))));
    let h = Harness::new(true, |over| over.linking = Some(failing.factory()));
    h.knowledge.start().await;
    let (reason, message) = paused(&h.knowledge.linking_status(None));
    assert_eq!(reason, KnowledgePauseReason::Error);
    assert!(message.contains("state.json is unreadable"), "{message}");
    assert_eq!(failing.logged(), ["build 1", "start 1", "stop 1"], "the module that did not start is stopped");
    h.close().await;
}

/// The session's record of a worker chat of `run_id`.
fn worker_of(run_id: &str) -> KnowledgeSessionInfo {
    KnowledgeSessionInfo { owner: Some(SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: run_id.to_owned() })), profile_id: None }
}

/// worker routes: the worker is the stamped principal only, and must be a worker chat of the run in flight
#[rt::test]
async fn worker_routes_take_the_worker_from_the_stamped_principal_only() {
    let linking = recording_linking(None);
    let h = Harness::new(true, |over| {
        over.linking = Some(linking.factory());
        over.session = Rc::new(|id| {
            Some(match id {
                "w1" => worker_of("kr_1"),
                "w-old" => worker_of("kr_0"),
                _ => KnowledgeSessionInfo::default(),
            })
        });
    });
    h.knowledge.start().await;
    let next = |agent: Option<&str>, payload: Value| {
        let request = Inject::post(knowledge_routes::WORKER_NEXT).json(&payload);
        h.send(match agent {
            Some(agent) => request.header("x-test-agent", agent),
            None => request,
        })
    };
    assert_eq!(next(Some("w1"), json!({})).await.json().unwrap(), json!({ "kind": "done", "reason": "run-finished" }));
    assert_eq!(linking.logged().last().unwrap(), "next w1");
    for (payload, agent) in [(json!({ "sessionId": "w1" }), None), (json!({}), Some("chat-1")), (json!({}), Some("w-old"))] {
        refusal(&next(agent, payload).await, 403, "KNOWLEDGE_NOT_A_WORKER");
    }
    // Visibility agrees: a worker sees no collection.
    assert!((h.knowledge.knowledge_for_session)("w1").await.unwrap().worker);
    h.close().await;
}

/// the worker routes are the unix-socket app's only: the remote app serves the rest without them
#[rt::test]
async fn the_worker_routes_are_the_unix_socket_apps_only() {
    let linking = recording_linking(None);
    let h = Harness::on(temp_dir("kg-service-"), true, KnowledgeRoutesMode::Remote, |over| {
        over.linking = Some(linking.factory());
        over.session = Rc::new(|id| Some(if id == "w1" { worker_of("kr_1") } else { KnowledgeSessionInfo::default() }));
    });
    h.knowledge.start().await;
    assert_eq!(h.get(knowledge_routes::STATUS).await.status_code, 200);
    assert_eq!(h.get(knowledge_routes::COLLECTIONS).await.status_code, 200);
    for url in [knowledge_routes::WORKER_NEXT, knowledge_routes::WORKER_SUBMIT] {
        let request = Inject::post(url).header("x-test-agent", "w1").json(&json!({ "taskId": "t", "answer": "{}" }));
        assert_eq!(h.send(request).await.status_code, 404, "{url}");
    }
    assert!(!linking.logged().iter().any(|line| line == "next w1"));
    h.close().await;
}

/// a profile ticking or unticking a collection (or renamed while it ticks one) refreshes the collection views; an unrelated edit does not
#[rt::test]
async fn a_profile_ticking_a_collection_refreshes_the_collection_views() {
    type Listener = Rc<dyn Fn(&str)>;
    let listeners: Rc<RefCell<Vec<Listener>>> = Rc::default();
    let settings = SessionProfileSettingsRecord { knowledge_collections: Some(json!([])), ..Default::default() };
    let manifest = SessionProfileManifestRecord { id: "p1".to_owned(), name: "SEO expert".to_owned(), settings, ..Default::default() };
    let profile = StoredSessionProfile { dir: String::new(), manifest, items: Vec::new(), has_instructions: false, cached_plugins: IndexSet::new() };
    let profiles = Rc::new(Profiles(RefCell::new(vec![profile])));
    let h = Harness::new(true, |over| {
        let listeners = listeners.clone();
        over.on_profile_change = Some(Rc::new(move |listener| {
            listeners.borrow_mut().push(listener);
            Subscription::new(|| {})
        }));
        over.profiles = profiles.clone();
    });
    h.start().await;
    let pushes = h.pushes.get();
    let changed = || {
        let listener = listeners.borrow()[0].clone();
        listener("p1");
        h.knowledge.settled()
    };

    profiles.0.borrow_mut()[0].manifest.settings.knowledge_collections = Some(json!(["kc_aaaaaaaaaa"]));
    changed().await;
    assert_eq!(h.collection_changes(), 1, "ticking a collection moves its profile chips");
    assert_eq!(h.pushes.get(), pushes + 1, "and the chats' manifests");

    profiles.0.borrow_mut()[0].manifest.name = "SEO lead".to_owned();
    changed().await;
    assert_eq!(h.collection_changes(), 2, "a rename shows under the collections it ticks");
    assert_eq!(h.pushes.get(), pushes + 1, "a rename changes no manifest");

    changed().await;
    assert_eq!(h.collection_changes(), 2, "an edit that moves nothing the views show");
    h.close().await;
}

/// Search with the vector index of the moment.
struct LinkSearch(RefCell<Rc<FakeVectorIndex>>);
impl LinkSearch {
    fn new() -> Rc<Self> {
        Rc::new(Self(RefCell::new(Rc::new(FakeVectorIndex::new()))))
    }
}
#[async_trait(?Send)]
impl KnowledgeLinkSearch for LinkSearch {
    fn vector_index(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.0.borrow().clone()
    }
    async fn vectors_idle(&self) {}
}

fn graph_over(store: &Rc<FakeStore>) -> Rc<KnowledgeGraph> {
    KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(silent_logger()) })
}

fn concept(id: &str, name: &str, entry_id: &str) -> Value {
    node(id, name, &[file(entry_id)], json!({}))
}

/// The ids of the entry's concepts, sorted.
fn concept_ids(view: &Rc<dyn KnowledgeLinkGraphView>, entry_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = view.concepts_of(entry_id).iter().map(|concept| concept.id.clone()).collect();
    ids.sort();
    ids
}

const E48: &str = "ke_aaaaaaaaaaaa";
const E72: &str = "ke_bbbbbbbbbbbb";
const E3D: &str = "ke_cccccccccccc";

/// linking's graph view: the vector index of the moment, an entry's concepts, and `contradicts` neighbours either way
#[rt::test]
async fn linkings_graph_view_reads_the_index_the_concepts_and_the_contradictions() {
    let store = FakeStore::new();
    let filed = "kc_aaaaaaaaaa";
    store.collection(filed, "SEO");
    store.put(E48, "wait 48 hours", &[filed], |_| {}, true);
    store.put(E72, "wait 72 hours", &[], |_| {}, true);
    let graph = graph_over(&store);
    let nodes = [concept("tactic-48h", "Wait 48 hours", E48), concept("tactic-72h", "Wait 72 hours", E72), concept("tool-x", "X", E72)];
    let edges = [edge("e1", "tactic-48h", "tactic-72h", None, "contradicts"), edge("e2", "tactic-72h", "tool-x", None, "uses")];
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let search = LinkSearch::new();
    let view = link_graph_view(store, graph, search.clone(), None);
    let first = search.0.borrow().clone();
    assert_eq!(at(&view.vectors()), at(&first));
    let second = Rc::new(FakeVectorIndex::new());
    search.0.replace(second.clone());
    assert_eq!(at(&view.vectors()), at(&second), "read per call: a model change swaps the index");
    assert_eq!(concept_ids(&view, E72), ["tactic-72h", "tool-x"]);
    assert_eq!(view.contradicting("tactic-48h"), ["tactic-72h"]);
    assert_eq!(view.contradicting("tactic-72h"), ["tactic-48h"], "an unfiled entry's concept counts too");
    assert!(view.contradicting("tool-x").is_empty());
    assert!(view.contradicting("nope").is_empty());
}

/// linking's graph view follows the concept-merge overlay: a merged concept's entries and `contradicts` edges are the kept concept's
#[rt::test]
async fn linkings_graph_view_follows_the_concept_merge_overlay() {
    let store = FakeStore::new();
    store.put(E48, "wait 48 hours", &[], |_| {}, true);
    store.put(E72, "wait 72 hours", &[], |_| {}, true);
    store.put(E3D, "wait three days", &[], |_| {}, true);
    let graph = graph_over(&store);
    let nodes =
        [concept("tactic-48h", "Wait 48 hours", E48), concept("tactic-72h", "Wait 72 hours", E72), concept("tactic-3d", "Wait three days", E3D)];
    load_graph(&graph, &nodes, &[edge("e1", "tactic-48h", "tactic-3d", None, "contradicts")]).await.unwrap();
    let view = link_graph_view(store, graph.clone(), LinkSearch::new(), None);
    assert_eq!(concept_ids(&view, E3D), ["tactic-3d"]);
    assert!(view.contradicting("tactic-72h").is_empty());
    graph.set_concept_merges(vec![ConceptMergeOverlay {
        id: "cm_wait".to_owned(),
        r#type: "tactic".to_owned(),
        into: "tactic-72h".to_owned(),
        merged: vec!["tactic-3d".to_owned()],
        similarity: 0.95,
        created_at: CHECKED_AT.to_owned(),
    }]);
    assert_eq!(concept_ids(&view, E3D), ["tactic-72h"], "the neighbour context names the kept concept");
    assert_eq!(concept_ids(&view, E72), ["tactic-72h"]);
    assert_eq!(view.contradicting("tactic-48h"), ["tactic-72h"], "the edge is re-pointed to the kept concept");
    assert_eq!(view.contradicting("tactic-72h"), ["tactic-48h"]);
    assert_eq!(view.contradicting("tactic-3d"), ["tactic-48h"], "a folded id answers its kept concept");
}

/// linking's `contradicting` reads the graph's adjacency, never a concept detail (no similar-concept ranking per concept)
#[rt::test]
async fn linkings_contradicting_reads_the_graphs_adjacency() {
    let store = FakeStore::new();
    store.put(E48, "wait 48 hours", &[], |_| {}, true);
    store.put(E72, "wait 72 hours", &[], |_| {}, true);
    let graph = graph_over(&store);
    let nodes = [concept("tactic-48h", "Wait 48 hours", E48), concept("tactic-72h", "Wait 72 hours", E72)];
    let edges = [edge("e1", "tactic-48h", "tactic-72h", None, "contradicts"), edge("e2", "tactic-72h", "tactic-48h", None, "contradicts")];
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let similar_calls = Rc::new(Cell::new(0));
    let calls = similar_calls.clone();
    graph.set_similar_concepts(Some(Rc::new(move |_| {
        calls.set(calls.get() + 1);
        Vec::new()
    })));
    let view = link_graph_view(store, graph, LinkSearch::new(), None);
    assert_eq!(view.contradicting("tactic-48h"), ["tactic-72h"], "two edges, one concept");
    assert_eq!(view.contradicting("tactic-72h"), ["tactic-48h"]);
    assert_eq!(similar_calls.get(), 0);
}

/// pair checks that change which entries contradict announce the graph once; checks that change nothing announce nothing
#[rt::test]
async fn pair_checks_that_change_which_entries_contradict_announce_the_graph_once() {
    let ids: Rc<RefCell<Vec<String>>> = Rc::default();
    let saved = ids.clone();
    // Three entries; the graph says the first two contradict.
    let linking = Module::starting(Rc::new(move |ports| {
        let saved = saved.clone();
        Box::pin(async move {
            let request: KnowledgeSaveRequest = json::from_value(json!({
                "entries": [
                    { "body": "Wait 48 hours.", "collections": ["SEO"] },
                    { "body": "Wait 72 hours.", "collections": ["SEO"] },
                    { "body": "Post daily.", "collections": ["SEO"] },
                ],
                "newCollections": [{ "name": "SEO", "description": "Search" }],
            }))?;
            let ids: Vec<String> = ports.store.save(request).await?.results.into_iter().map(|result| result.entry_id).collect();
            let nodes = [
                concept("tactic-48h", "Wait 48 hours", &ids[0]),
                concept("tactic-72h", "Wait 72 hours", &ids[1]),
                concept("tactic-daily", "Post daily", &ids[2]),
            ];
            saved.replace(ids);
            load_graph(&ports.graph, &nodes, &[edge("x1", "tactic-48h", "tactic-72h", None, "contradicts")]).await
        })
    }));
    let h = Harness::new(true, |over| over.linking = Some(linking.factory()));
    h.start().await;
    let check = |x: &str, y: &str, verdict| {
        let (a, b) = if x < y { (x, y) } else { (y, x) };
        KnowledgePairCheck { a: a.to_owned(), b: b.to_owned(), verdict, note: None, checked_at: CHECKED_AT.to_owned() }
    };
    use KnowledgePairCheckVerdict::{Consistent, Contradicts, Unrelated};
    let [e48, e72, daily] = <[String; 3]>::try_from(ids.borrow().clone()).unwrap();
    let before = h.graph_changes();
    linking.checks.record(vec![check(&e48, &e72, Contradicts)]);
    assert_eq!(h.graph_changes() - before, 0, "it confirms what the graph said");
    linking.checks.record(vec![check(&e48, &e72, Contradicts), check(&e72, &daily, Unrelated)]);
    assert_eq!(h.graph_changes() - before, 0, "nothing contradicted there");
    linking.checks.record(vec![check(&e48, &e72, Contradicts), check(&e72, &daily, Unrelated), check(&e48, &daily, Contradicts)]);
    assert_eq!(h.graph_changes() - before, 1, "a new contradiction");
    h.knowledge.settled().await;
    let statuses_before = h.statuses().len();
    linking.checks.record(vec![check(&e48, &e72, Consistent), check(&e72, &daily, Unrelated), check(&e48, &daily, Contradicts)]);
    assert_eq!(h.graph_changes() - before, 2, "the checker overrides the graph's guess");
    h.knowledge.settled().await;
    assert_eq!(h.statuses().len(), statuses_before + 1, "the status follows");
    h.close().await;
}
