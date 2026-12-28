//! Port of apps/daemon/src/knowledge/e2e-tools.test.ts
//!
//! The knowledge tools end to end (Knowledge Graph plugin spec, "Agent tools", goal 2): the real `KnowledgeService` behind the daemon's own app
//! (`create_server`, unix transport), driven through the catalog executor and the in-process client with each chat's principal, as an in-chat
//! call runs. Real store, search (a fake embedder), Agent Profiles and visibility; the chats' tab records are a map. Covers: collections, saving
//! from a Global and a profile chat, visibility in search and get, a relabel leaving the myKG mirror alone, deletes, the manifest read and the
//! manifests the session-tools refresher builds from it, the manifest pushes, the plugin switch, and a linking run: the real linking service and
//! a fake `mykg` child (`linking/fixtures/fake-mykg.mjs`), its tasks answered by fake worker chats calling the real worker tools (executor →
//! in-process client with the worker's principal → worker routes → inbox broker), ending with the graph loaded and `knowledge_search` returning
//! concept hits, scoped like entries.
use crate::assert_matches_re;
use crate::support::{LOCAL, NoAccounts, Root, chat_of, config, content, inject_api, list, pluck, resolved_split, server_with, text_of};
use async_trait::async_trait;
use bytes::Bytes;
use fastify::{Fastify, Inject};
use futures::StreamExt;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifestPurpose;
use orq_api_5::api_pkg::{
    AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, CreateSessionProfileRequest, KNOWLEDGE_CHANGED_EVENT, KNOWLEDGE_GRAPH_CHANGED_EVENT,
    KNOWLEDGE_GRAPH_STATUS_EVENT, KNOWLEDGE_GRAPHS_EVENT, KNOWLEDGE_ROOT_GRAPH_ID, KNOWLEDGE_STATUS_EVENT, KnowledgeLinkingState, KnowledgeRunOutcome,
    KnowledgeSessionOwner, KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask, SessionOwner,
    SessionProfileDetail, SessionProfileSettingsDraft, SessionSummary, UpdateSessionProfileRequest, knowledge_routes as routes, with_knowledge_graph,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_auth_1::session_tools::session_tools_refresh::{SessionToolsRefreshDeps, SessionToolsRefreshThread, SessionToolsRefresher, ThreadManifest};
use orq_boxes_service_2::session_tools::manifest::{KNOWLEDGE_WORKER_TOOLS, ManifestKnowledge};
use orq_boxes_service_2::session_tools::instructions::KnowledgeGraphNames;
use orq_config_3::config_pkg::{
    AgentAdapterId, knowledge_entries_dir, knowledge_graph_dir, knowledge_graph_plugin_dir, knowledge_graphs_dir, knowledge_mykg_dir,
    knowledge_mykg_input_dir, knowledge_state_path,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse};
use orq_knowledge_1::knowledge::service::{KnowledgePublisher, KnowledgeService, KnowledgeServiceOptions, KnowledgeSessionInfo};
use orq_knowledge_1::knowledge::test_fakes::{FakeEmbedders, FakeKnowledgePlugins, FakeRuntime, fake_embedders};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeLinkingPort;
use orq_knowledge_linking_1::knowledge::linking::runner::{MykgProcessProbe, SpawnMykg};
use orq_knowledge_linking_1::knowledge::linking::testing::{
    FAKE_RUNTIME, FakeAccountBehaviour, FakeWorkerPort, FakeWorkerPortOptions, FakeWorkerTools, fake_spawn,
};
use orq_knowledge_linking_2::knowledge::linking::indexer_profile::KNOWLEDGE_INDEXER_PROFILE_ID;
use orq_knowledge_linking_2::knowledge::linking::service::{KnowledgeLinkingOptions, KnowledgeLinkingService};
use orq_knowledge_search_3::knowledge::search::test_fakes::silent_logger;
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{Audience, ThreadCaller};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use orq_root_7::daemon_index::{ResolvedPaths, Services};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use orq_workflows_1::workflows::contracts::Clock;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::fs::{WatchOptions, sync, watch};
use rt::json::{Value, parse, stringify, to_value};
use rt::process::Signal;
use rt::{Deferred, Result, re};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use zip_js::{Options as ZipOptions, ReadStreamOptions};

const MAIN: &str = KNOWLEDGE_ROOT_GRAPH_ID;

type Linkings = Rc<RefCell<HashMap<String, Rc<KnowledgeLinkingService>>>>;

/// What the service published on the `/events` channel: types and payloads.
#[derive(Default)]
struct Published(RefCell<Vec<(String, Value)>>);
impl KnowledgePublisher for Published {
    fn publish(&self, _channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push((r#type.to_owned(), payload));
    }
}
impl Published {
    /// `field` of every payload of `type`.
    fn of(&self, r#type: &str, field: &str) -> Vec<Value> {
        self.0.borrow().iter().filter(|(kind, _)| kind == r#type).map(|(_, payload)| payload[field].clone()).collect()
    }
}

/// No process is a myKG left behind.
struct NoProbe;
#[async_trait(?Send)]
impl MykgProcessProbe for NoProbe {
    async fn cmdline(&self, _pid: i64) -> Option<String> {
        None
    }
    async fn start_time(&self, _pid: i64) -> Option<i64> {
        None
    }
    fn signal(&self, _pid: i64, _signal: Signal) -> bool {
        false
    }
}

/// myKG children alive now, and the most there ever were at once.
#[derive(Default)]
struct Mykg {
    live: Cell<usize>,
    most: Cell<usize>,
}
impl Mykg {
    /// The fake myKG, its children counted.
    fn spawn(self: &Rc<Self>) -> SpawnMykg {
        let (counts, spawn) = (self.clone(), fake_spawn());
        Rc::new(move |file, args, options| {
            let child = spawn(file, args, options)?;
            counts.live.set(counts.live.get() + 1);
            counts.most.set(counts.most.get().max(counts.live.get()));
            let ended = counts.clone();
            child.once_exit(move |_, _| ended.live.set(ended.live.get() - 1));
            Ok(child)
        })
    }
}

/// Chats calling the tools through the executor, no approval port behind it.
struct Chats {
    api: Rc<dyn DaemonApi>,
    workspaces: String,
}
impl Chats {
    async fn call(&self, thread_id: &str, name: &str, args: Value) -> CallToolResult {
        let caller = ThreadCaller {
            thread_id: thread_id.into(),
            workspace: "acme".into(),
            ..chat_of(&self.workspaces, "Landing page", RuntimeMode::ApprovalRequired)
        };
        let deps = ExecutorDeps { approvals: Some(None), ..Default::default() };
        let env = CallEnv { caller: caller.into(), api: self.api.clone(), signal: AbortSignal::never(), principal: None };
        execute_tool_call(&deps, ToolCall::new(name, args), env).await
    }
    /// The text a call that succeeds answers.
    async fn text(&self, thread_id: &str, name: &str, args: Value) -> String {
        let result = self.call(thread_id, name, args).await;
        let out = text_in(&result);
        assert_eq!(result.is_error, None, "{name}: {out}");
        out
    }
    /// A refused call's code and text.
    async fn refused(&self, thread_id: &str, name: &str, args: Value) -> (String, String) {
        let result = self.call(thread_id, name, args).await;
        assert_eq!(result.is_error, Some(true), "{name} succeeded");
        (text_of(&content(&result), "code"), text_in(&result))
    }
    /// A refused call's code.
    async fn refusal(&self, thread_id: &str, name: &str, args: Value) -> String {
        self.refused(thread_id, name, args).await.0
    }
}

/// The text of a result.
fn text_in(result: &CallToolResult) -> String {
    let texts = result.content.iter().filter_map(|part| match part {
        ContentBlock::Text(text) => Some(text.text.as_str()),
        _ => None,
    });
    texts.collect()
}

/// The worker chat's two tool calls, through the executor like an in-chat call; the rendered text is read back into the protocol the fake chat
/// works with.
struct WorkerTools {
    chats: Rc<Chats>,
    next: Cell<usize>,
    submit: Cell<usize>,
    refused: Cell<usize>,
}
#[async_trait(?Send)]
impl FakeWorkerTools for WorkerTools {
    async fn next(&self, session_id: &str) -> Result<KnowledgeWorkerNextResponse> {
        self.next.set(self.next.get() + 1);
        Ok(parse_worker_text(&self.chats.text(session_id, "knowledge_worker_next_task", json!({})).await))
    }
    async fn submit(&self, session_id: &str, task_id: &str, answer: &str) -> Result<KnowledgeWorkerSubmitResponse> {
        self.submit.set(self.submit.get() + 1);
        let result = self.chats.call(session_id, "knowledge_worker_submit", json!({ "taskId": task_id, "answer": answer })).await;
        let out = text_in(&result);
        if result.is_error == Some(true) {
            self.refused.set(self.refused.get() + 1);
            assert_eq!(content(&result)["code"], "KNOWLEDGE_INVALID", "{out}");
            return Ok(KnowledgeWorkerSubmitResponse::Refused { error: out });
        }
        let next = out.strip_prefix("Accepted.\n").unwrap_or_else(|| panic!("{out}"));
        Ok(KnowledgeWorkerSubmitResponse::Accepted { next: parse_worker_text(next) })
    }
}

/// One server.
struct Harness {
    appdir: String,
    plugins: Rc<FakeKnowledgePlugins>,
    profiles: Rc<SessionProfileService>,
    sessions: Rc<RefCell<HashMap<String, KnowledgeSessionInfo>>>,
    knowledge: Rc<KnowledgeService>,
    embedders: Rc<FakeEmbedders>,
    clock: Rc<FakeClock>,
    workers: Rc<FakeWorkerPort>,
    worker_tools: Rc<WorkerTools>,
    chats: Rc<Chats>,
    refresher: Rc<SessionToolsRefresher>,
    /// Every graph's linking service, by graph id.
    linkings: Linkings,
    /// Per graph: whether its linking was given the subject-neutral prompts (else it keeps myKG's own).
    neutral_prompts: Rc<RefCell<HashMap<String, bool>>>,
    events: Rc<Published>,
    mykg: Rc<Mykg>,
    pushes: Rc<Cell<usize>>,
    app: Fastify,
    _root: Root,
}
impl Harness {
    async fn new() -> Self {
        let root = Root::new("kg-e2e-", &["workspaces"]);
        let (appdir, workspaces) = (root.join("appdir"), root.join("workspaces"));
        let plugins = FakeKnowledgePlugins::new(true);
        let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.clone(), now: None, new_id: None });
        store.init().await.unwrap();
        let profiles = SessionProfileService::new(SessionProfileServiceOptions::new(store.clone()));
        let sessions: Rc<RefCell<HashMap<String, KnowledgeSessionInfo>>> = Rc::default();
        let embedders = fake_embedders();
        let runtime = FakeRuntime::new();
        runtime.set(Some(FAKE_RUNTIME.clone()));
        let clock = FakeClock::starting_at("2026-10-24T09:00:00.000Z");
        // The indexing chats: they work the inbox through the real worker tools (`WorkerTools`, set once the in-process API exists).
        let now = clock.clone();
        let behaviour = FakeAccountBehaviour { invalid_first: true, ..Default::default() };
        let answering =
            FakeWorkerPortOptions { behaviour: [("acct-1".to_owned(), behaviour)].into(), answer_for: Some(Rc::new(answer_for)), tools: None };
        let workers = FakeWorkerPort::new(vec!["acct-1".into()], Rc::new(move || now.now()), answering);
        let (linkings, neutral_prompts, mykg) = (Linkings::default(), Rc::<RefCell<HashMap<String, bool>>>::default(), Rc::<Mykg>::default());
        let (events, pushes) = (Rc::<Published>::default(), Rc::<Cell<usize>>::default());
        let linking = {
            let (appdir, workers, clock) = (appdir.clone(), workers.clone(), clock.clone());
            let (linkings, neutral_prompts, mykg) = (linkings.clone(), neutral_prompts.clone(), mykg.clone());
            move |ports: orq_knowledge_1::knowledge::service::KnowledgeLinkingFactoryPorts| {
                neutral_prompts.borrow_mut().insert(ports.graph_id.clone(), ports.system_prompt_for.is_some());
                let options =
                    KnowledgeLinkingOptions::new(appdir.clone(), ports.runtime, ports.settings, ports.store, ports.graph, workers.clone(), clock.clone());
                let built = KnowledgeLinkingService::new(KnowledgeLinkingOptions {
                    graph_dir: Some(ports.graph_dir),
                    turn: Some(ports.turn),
                    system_prompt_for: ports.system_prompt_for,
                    graph_view: Some(ports.graph_view),
                    round_tasks: ports.round_tasks,
                    spawn: Some(mykg.spawn()),
                    process_probe: Some(Rc::new(NoProbe)),
                    ..options
                });
                linkings.borrow_mut().insert(ports.graph_id, built.clone());
                Ok(built as _)
            }
        };
        let (tabs, worker_tabs) = (sessions.clone(), workers.clone());
        let (changes, pushed) = (profiles.clone(), pushes.clone());
        let knowledge = KnowledgeService::new(KnowledgeServiceOptions {
            on_profile_change: Some(Rc::new(move |listener| {
                let on_deleted = listener.clone();
                let changed = changes.events.changed.on(move |payload| listener(&payload.profile_id));
                let deleted = changes.events.deleted.on(move |payload| on_deleted(&payload.profile_id));
                Subscription::new(move || {
                    changed.off();
                    deleted.off();
                })
            })),
            tools_changed: Some(Rc::new(move || pushed.set(pushed.get() + 1))),
            linking: Some(Rc::new(linking)),
            runtime: Some(runtime),
            embedders: Some(embedders.factory()),
            logger: Some(silent_logger()),
            ..KnowledgeServiceOptions::new(
                appdir.clone(),
                plugins.clone(),
                Rc::new(NoAccounts),
                Rc::new(move |id| tabs.borrow().get(id).cloned().or_else(|| worker_tab(&worker_tabs, id))),
                store,
                events.clone(),
            )
        });
        let resolved = ResolvedPaths {
            base_dir: appdir.clone(),
            daemon_dir: format!("{appdir}/daemon"),
            workspaces_meta_file: root.join("workspaces.json"),
            ..resolved_split(&root.path)
        };
        let app = server_with(config(), resolved, Services { knowledge: Some(knowledge.clone()), ..Services::default() }, LOCAL);
        let chats = Rc::new(Chats { api: inject_api(&app, &workspaces), workspaces });
        let worker_tools = Rc::new(WorkerTools { chats: chats.clone(), next: Cell::new(0), submit: Cell::new(0), refused: Cell::new(0) });
        workers.tools.replace(Some(worker_tools.clone()));
        // As in the daemon: started once the in-process API exists.
        knowledge.start().await;
        let refresher = refresher(&knowledge, &sessions, &workers);
        Self {
            appdir,
            plugins,
            profiles,
            sessions,
            knowledge,
            embedders,
            clock,
            workers,
            worker_tools,
            chats,
            refresher,
            linkings,
            neutral_prompts,
            events,
            mykg,
            pushes,
            app,
            _root: root,
        }
    }
    /// The chat `id` on the Agent Profile `profile` (none: Global).
    fn open(&self, id: &str, profile: Option<&SessionProfileDetail>) {
        let info = KnowledgeSessionInfo { profile_id: profile.map(|profile| profile.id.clone()), owner: None };
        self.sessions.borrow_mut().insert(id.to_owned(), info);
    }
    async fn text(&self, thread_id: &str, name: &str, args: Value) -> String {
        self.chats.text(thread_id, name, args).await
    }
    async fn refused(&self, thread_id: &str, name: &str, args: Value) -> (String, String) {
        self.chats.refused(thread_id, name, args).await
    }
    async fn refusal(&self, thread_id: &str, name: &str, args: Value) -> String {
        self.chats.refusal(thread_id, name, args).await
    }
    /// The tools a chat's manifest advertises.
    async fn tools_of(&self, thread_id: &str) -> Vec<String> {
        match self.refresher.manifest(thread_id, SessionToolsManifestPurpose::Check).await {
            ThreadManifest::Manifest(manifest) => manifest.tools,
            _ => panic!("no manifest for {thread_id}"),
        }
    }
    async fn seen_by(&self, session_id: &str) -> ManifestKnowledge {
        (self.knowledge.knowledge_for_session)(session_id).await.unwrap()
    }
    /// A request of the user's own client: its status and body.
    async fn user(&self, method: &str, url: &str, payload: Option<Value>) -> (i64, Value) {
        let request = Inject::new(method, url);
        let response = self.app.inject(if let Some(payload) = &payload { request.json(payload) } else { request }).await.unwrap();
        (response.status_code, if response.body().is_empty() { Value::Null } else { parse(response.body()).unwrap() })
    }
    async fn get(&self, url: &str) -> Value {
        let (status, body) = self.user("GET", url, None).await;
        assert_eq!(status, 200, "{url}: {body}");
        body
    }
    /// What the user's POST that creates something answers.
    async fn made(&self, url: &str, payload: Value) -> Value {
        let (status, body) = self.user("POST", url, Some(payload)).await;
        assert_eq!(status, 201, "{url}: {body}");
        body
    }
    async fn collection(&self, name: &str, graph: Option<&str>) -> Value {
        let described = json!({ "name": name, "description": format!("{name} notes.") });
        self.made(&with_knowledge_graph(routes::COLLECTIONS, graph), described).await
    }
    async fn status(&self, graph: &str) -> Value {
        self.get(&with_knowledge_graph(routes::STATUS, Some(graph))).await
    }
    async fn collections(&self, graph: &str) -> Value {
        self.get(&with_knowledge_graph(routes::COLLECTIONS, Some(graph))).await["collections"].clone()
    }
    /// The names of the graphs there are, or those `session_id` sees.
    async fn graphs(&self, session_id: Option<&str>) -> Vec<String> {
        let url = session_id.map_or(routes::GRAPHS.to_owned(), |id| format!("{}?sessionId={id}", routes::GRAPHS));
        pluck(&self.get(&url).await["graphs"], "name")
    }
    /// A new Agent Profile seeing `collections` and, whole, `graphs`.
    async fn profile(&self, name: &str, collections: &[&Value], graphs: &[&Value]) -> SessionProfileDetail {
        let settings = SessionProfileSettingsDraft { knowledge_graphs: (!graphs.is_empty()).then(|| ids_of(graphs)), ..ticking(collections) };
        self.profiles.create(CreateSessionProfileRequest { name: name.into(), settings: Some(settings), ..Default::default() }).await.unwrap()
    }
    fn linking(&self, graph: &str) -> Rc<KnowledgeLinkingService> {
        self.linkings.borrow().get(graph).expect("linking was built").clone()
    }
    /// The graph as a file, and the name it downloads as.
    async fn export(&self, graph: &str) -> (String, Vec<u8>) {
        let response = self.app.inject(Inject::get(routes::graph_export(graph))).await.unwrap();
        assert_eq!(response.status_code, 200, "{}", response.body());
        assert_eq!(response.header("content-type"), Some("application/zip"));
        let disposition = response.header("content-disposition").expect("a file");
        (re!(r#"filename="([^"]+)""#).exec(disposition).expect("a file name").str(1).to_owned(), response.raw_payload.to_vec())
    }
    async fn import(&self, url: &str, data: &[u8], content_type: &str) -> (i64, Value) {
        let request = Inject::post(url).header("content-type", content_type).payload(data.to_vec());
        let response = self.app.inject(request).await.unwrap();
        (response.status_code, parse(response.body()).unwrap())
    }
    /// What an export or an import left behind. The import route removes the upload once its answer is out, so that is waited for: watched, never
    /// polled.
    async fn scratch(&self) -> Vec<String> {
        let dir = knowledge_graphs_dir(&self.appdir);
        let read = move || sync::readdir(&dir).unwrap().into_iter().filter(|name| name.starts_with('.')).collect::<Vec<_>>();
        let uploads = |names: &[String]| names.iter().any(|name| name.ends_with(".upload"));
        let removed = Deferred::new();
        let watcher = watch(&knowledge_graphs_dir(&self.appdir), WatchOptions::default(), {
            let (read, removed) = (read.clone(), removed.clone());
            move |_| {
                if !removed.is_settled() && !uploads(&read()) {
                    removed.resolve(());
                }
            }
        });
        if uploads(&read()) {
            removed.promise().await;
        }
        watcher.unwrap().close();
        read()
    }
    /// The arguments of every myKG run in the graph's directory.
    fn mykg_runs(&self, graph: &str) -> Vec<Value> {
        let dir = knowledge_mykg_dir(&self.appdir, Some(&knowledge_graph_dir(&self.appdir, graph)));
        let log = sync::read_file_to_string(&format!("{dir}/fake-mykg.log")).unwrap_or_default();
        log.lines().map(|line| parse(line).unwrap()["argv"].clone()).collect()
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.knowledge.stop().await;
    }
}

/// A worker chat's tab: owned by the plugin for its run, on the managed indexer profile.
fn worker_tab(workers: &FakeWorkerPort, id: &str) -> Option<KnowledgeSessionInfo> {
    let sessions = workers.sessions.borrow();
    let worker = sessions.iter().find(|session| session.id == id)?;
    Some(KnowledgeSessionInfo { profile_id: Some(KNOWLEDGE_INDEXER_PROFILE_ID.to_owned()), owner: Some(indexer(&worker.run_id)) })
}
fn indexer(run_id: &str) -> SessionOwner {
    SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: run_id.into() })
}

/// The manifests the session-tools refresher builds for these chats from the service's read.
fn refresher(
    knowledge: &Rc<KnowledgeService>,
    sessions: &Rc<RefCell<HashMap<String, KnowledgeSessionInfo>>>,
    workers: &Rc<FakeWorkerPort>,
) -> Rc<SessionToolsRefresher> {
    let api = FakeDaemonApi::new();
    api.on(DaemonMethod::Get, AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, DaemonResponse { status: 200, body: json!({ "servers": [] }) });
    let (tabs, workers) = (sessions.clone(), workers.clone());
    api.on_fn(DaemonMethod::Get, "/api/sessions", move |_| {
        let tabs: Vec<String> = tabs.borrow().keys().cloned().collect();
        let working: Vec<String> = workers.sessions.borrow().iter().map(|worker| worker.id.clone()).collect();
        let rows = tabs.into_iter().chain(working).map(|id| SessionSummary {
            owner: worker_tab(&workers, &id).and_then(|tab| tab.owner),
            id,
            ..chat_summary()
        });
        Ok(DaemonResponse { status: 200, body: to_value(&rows.collect::<Vec<_>>()) })
    });
    SessionToolsRefresher::new(SessionToolsRefreshDeps {
        knowledge_for_session: Some(knowledge.knowledge_for_session.clone()),
        ..SessionToolsRefreshDeps::new(
            |_| Some(SessionToolsRefreshThread::new(AgentAdapterId::Claude, "system", "")),
            Vec::new,
            || catalog_for(Audience::Chat),
            move || Some(api.clone() as Rc<dyn DaemonApi>),
            Rc::new(|_, _| Box::pin(async { Ok(None) })),
        )
    })
}

/// Pass 2 answers: one concept per entry file, named after what the entry is about.
fn answer_for(task: &KnowledgeWorkerTask) -> String {
    const CONCEPTS: [(&str, &str, &str); 3] = [
        ("Ads learning phase", "tactic-learningphase", "Learning phase budget cap"),
        ("Alternatives pages", "tactic-alternativespages", "Alternatives pages"),
        ("Screenshots", "tactic-storescreenshots", "Outcome-first store screenshots"),
    ];
    let file = re!(r"^FILE (\S+)", "m").exec(&task.input).filter(|_| task.step == "pass2");
    let Some(file) = file.map(|found| found.str(1).to_owned()) else { return stringify(&json!({ "concepts": [], "properties": [] })) };
    let known = CONCEPTS.iter().find(|(title, ..)| task.input.contains(title));
    let (id, kind, name) = match known {
        Some((_, id, name)) => ((*id).to_owned(), "Tactic", *name),
        None => (format!("topic-{}", &file[3..15]), "Topic", file.as_str()),
    };
    let name = json!({ "value": name, "confidence": 0.9 });
    let node = json!({ "id": id, "type": kind, "confidence": 0.9, "attributes": { "name": name }, "source_files": [file] });
    stringify(&json!({ "nodes": [node], "edges": [] }))
}

/// The worker tools' text, read back into the protocol (`renderWorkerNext`).
fn parse_worker_text(out: &str) -> KnowledgeWorkerNextResponse {
    if let Some(done) = re!(r"^No task \((run-finished|session-budget|run-cancelled)\)\.").exec(out) {
        return KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::from_name(done.str(1)).unwrap() };
    }
    let head = re!(r"^Task (\S+) · step (\S+) · answer ≤ (\d+) tokens · (\d+) more waiting").exec(out).unwrap_or_else(|| panic!("{out}"));
    let same = re!(r"\nInstructions: the same as task (\S+)\.\n").exec(out).map(|same| same.str(1).to_owned());
    let (before, rest) = out.split_once("\n\nInput:\n").expect("an input");
    let (input, _) = rest.rsplit_once("\n\nReply with knowledge_worker_submit").expect("how to reply");
    let instructions = same.is_none().then(|| before.split_once("\nInstructions:\n").expect("instructions").1.to_owned());
    let task = KnowledgeWorkerTask {
        task_id: head.str(1).into(),
        step: head.str(2).into(),
        instructions,
        same_instructions_as: same,
        input: input.into(),
        max_tokens: head.str(3).parse().unwrap(),
        remaining: head.str(4).parse().unwrap(),
    };
    KnowledgeWorkerNextResponse::Task { task }
}

/// The ids of the entries a `knowledge_save` answer names.
fn saved_ids(out: &str) -> Vec<String> {
    re!(r"(?:saved|already saved as) (ke_[a-z0-9]{12})", "g").match_all(out).map(|found| found.str(1).to_owned()).collect()
}
/// [`saved_ids`] of exactly `N` entries.
#[track_caller]
fn saved<const N: usize>(out: &str) -> [String; N] {
    saved_ids(out).try_into().unwrap_or_else(|ids| panic!("{N} entries, not {ids:?}: {out}"))
}
/// An entry to save.
fn entry(title: &str, body: &str, collection: &str) -> Value {
    json!({ "title": title, "body": body, "collections": [collection] })
}
fn entries(rows: Value) -> Value {
    json!({ "entries": rows })
}
/// `{ id }`, `{ ids }`, `{ query }`.
fn id(id: &str) -> Value {
    json!({ "id": id })
}
fn ids(ids: &[&str]) -> Value {
    json!({ "ids": ids })
}
fn query(query: &str) -> Value {
    json!({ "query": query })
}
/// `query` in one graph.
fn query_in(graph: &str, query: &str) -> Value {
    json!({ "graph": graph, "query": query })
}
fn ids_of(rows: &[&Value]) -> Vec<String> {
    rows.iter().map(|row| text_of(row, "id")).collect()
}
/// The profile settings that tick `collections` (none: no selection).
fn ticking(collections: &[&Value]) -> SessionProfileSettingsDraft {
    SessionProfileSettingsDraft { knowledge_collections: (!collections.is_empty()).then(|| ids_of(collections)), ..Default::default() }
}
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}
/// The row whose `id` is this one.
#[track_caller]
fn row<'a>(rows: &'a Value, id: &str) -> &'a Value {
    list(rows).iter().find(|row| row["id"] == id).expect("the row")
}
fn exists(path: &str) -> bool {
    sync::stat(path).is_ok()
}

/// Resolves once `holds`, re-checked on every status event of `linkings` (never a sleep).
async fn until(linkings: &[&Rc<KnowledgeLinkingService>], holds: impl Fn() -> bool + 'static) {
    let (done, holds) = (Deferred::new(), Rc::new(holds));
    let watched: Vec<Subscription> = linkings
        .iter()
        .map(|linking| {
            let (done, holds) = (done.clone(), holds.clone());
            linking.events.status.on(move |()| {
                if !done.is_settled() && holds() {
                    done.resolve(());
                }
            })
        })
        .collect();
    if !holds() {
        done.promise().await;
    }
    watched.iter().for_each(Subscription::off);
}
fn runs_over(linking: &KnowledgeLinkingService) -> usize {
    linking.snapshot().recent_runs.iter().filter(|run| run.outcome != KnowledgeRunOutcome::Running).count()
}
/// `runs` runs of the graph are over.
async fn linked(linking: &Rc<KnowledgeLinkingService>, runs: usize) {
    let watched = linking.clone();
    until(&[linking], move || runs_over(&watched) >= runs).await;
}
/// The graph's last run.
fn last_run(linking: &KnowledgeLinkingService) -> Value {
    to_value(&linking.snapshot().last_run)
}
/// Checks the last run: how it ended, its mode and how many entries it linked.
#[track_caller]
fn assert_last_run(linking: &KnowledgeLinkingService, mode: &str, entries: i64) {
    let run = last_run(linking);
    let snapshot = linking.snapshot();
    assert_eq!((&run["outcome"], &run["mode"], &run["entries"]), (&json!("ok"), &json!(mode), &json!(entries)), "{snapshot:?}");
}

/// knowledge tools end to end: save from Global and profile chats, visibility in search and get, relabel, delete, manifests, the plugin switch, and a linking run through the worker tools
#[rt::test]
async fn knowledge_tools_end_to_end() {
    let h = Harness::new().await;
    let sees = |searchable: bool, names: &[&str]| ManifestKnowledge {
        enabled: true,
        searchable,
        visible_collection_names: names.iter().map(|&name| name.to_owned()).collect(),
        ..Default::default()
    };

    // Collections, as the user makes them in the Knowledge tab.
    let make = async |name: &str, description: &str| h.made(routes::COLLECTIONS, json!({ "name": name, "description": description })).await;
    let seo = make("SEO", "Ranking in search engines and AI answers.").await;
    let ads = make("Ads", "Paid acquisition.").await;
    let saas = make("SaaS", "Running a SaaS.").await;
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), 3, "every new collection name pushes the chats' manifests");

    // Chats: Global, an Ads-only profile, a profile without collections, a worker.
    let ads_expert = h.profile("Ads expert", &[&ads], &[]).await;
    let plain = h.profile("Plain", &[], &[]).await;
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), 4, "a profile that ticks collections pushes the manifests; one that ticks none does not");
    h.open("global", None);
    h.open("ads-chat", Some(&ads_expert));
    h.open("plain-chat", Some(&plain));
    // A chat that says it is an indexer, but of no run in flight.
    let lying = KnowledgeSessionInfo { profile_id: None, owner: Some(indexer("kr_000000000000")) };
    h.sessions.borrow_mut().insert("worker".into(), lying);

    assert_eq!(h.seen_by("global").await, sees(true, &["SEO", "Ads", "SaaS"]));
    assert_eq!(h.seen_by("ads-chat").await, sees(true, &["Ads"]));
    assert_eq!(h.seen_by("plain-chat").await, sees(false, &[]));
    assert!(h.seen_by("worker").await.worker);

    // Saving.
    let cloudflare = "Case study: Cloudflare got cited by AI answer engines after publishing original data and comparison tables.";
    let case_study = json!({
        "body": cloudflare, "title": "Cloudflare case study", "author": "Kevin", "handle": "@kev", "kind": "case study", "collections": ["SEO"]
    });
    let from_global = h.text("global", "knowledge_save", entries(json!([case_study]))).await;
    // Nothing links before the debounce: reported as queued.
    assert_matches_re!(from_global, r"^Saved 1 entry; linking queued\.");
    let [cloudflare_id] = &saved(&from_global);

    // A profile chat files by content: into SEO, which it cannot see, and into a collection it creates.
    let filed = json!({
        "entries": [
            entry("Ads learning phase", "Cap the daily budget while a campaign learns; raise spend after 50 conversions.", "Ads"),
            entry("Alternatives pages", "Alternatives pages: one page per competitor, [competitor] vs [you], with honest tables.", "seo"),
            entry("Screenshots", "App store screenshots: lead with the outcome, not the feature list.", "Mobile apps"),
        ],
        "newCollections": [{ "name": "Mobile apps", "description": "Building and publishing mobile apps." }],
    });
    let from_ads = h.text("ads-chat", "knowledge_save", filed).await;
    assert!(from_ads.contains("Created collection \"Mobile apps\": tell the user."), "{from_ads}");
    let [learning, alternatives, _screenshots] = &saved(&from_ads);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), 5, "a collection created by a save pushes the manifests too");

    // knowledge_collections lists every collection, for choosing where to save.
    let listed = h.text("ads-chat", "knowledge_collections", json!({})).await;
    for name in ["SEO (2)", "Ads (1)", "SaaS (0)", "Mobile apps (1)"] {
        assert!(listed.contains(&format!("- {name}")), "{listed}");
    }

    // Visibility in search and get.
    let global_hits = h.text("global", "knowledge_search", query("ranking in chatgpt")).await;
    assert!(global_hits.contains(cloudflare_id), "by meaning, not words: {global_hits}");
    let ads_hits = h.text("ads-chat", "knowledge_search", query("comparison tables competitor cloudflare budget")).await;
    assert!(ads_hits.contains(learning), "{ads_hits}");
    assert!(!ads_hits.contains(cloudflare_id) && !ads_hits.contains(alternatives), "no SEO entry for the Ads chat: {ads_hits}");
    assert!(ads_hits.contains("over Ads)"), "{ads_hits}");
    // A hidden entry answers like an unknown one.
    assert_eq!(h.refusal("ads-chat", "knowledge_get", id(cloudflare_id)).await, "KNOWLEDGE_NOT_FOUND");
    let in_seo = json!({ "query": "tables", "collections": ["SEO"] });
    assert_eq!(h.refusal("ads-chat", "knowledge_search", in_seo).await, "KNOWLEDGE_UNKNOWN_COLLECTION");
    let read = h.text("ads-chat", "knowledge_get", id(learning)).await;
    assert_matches_re!(read, r"cite: \[Ads learning phase\]\(orquester-knowledge:entry\/ke_");
    assert!(read.ends_with("Cap the daily budget while a campaign learns; raise spend after 50 conversions."), "{read}");
    // A chat whose profile ticks nothing, and a session the daemon does not know, see nothing.
    let nothing = h.text("plain-chat", "knowledge_search", query("budget")).await;
    assert!(nothing.starts_with("No knowledge found (over no collection)"), "{nothing}");
    assert!(h.text("stranger", "knowledge_search", query("budget")).await.starts_with("No knowledge found"));

    // Relabelling never touches the myKG mirror.
    let mirror = format!("{}/{cloudflare_id}.md", knowledge_mykg_input_dir(&h.appdir, None));
    let mirrored = || (sync::read_file_to_string(&mirror).unwrap(), sync::stat(&mirror).unwrap().mtime_ms());
    let before = mirrored();
    assert!(before.0.starts_with("Author: Kevin (@kev)"), "{}", before.0);
    assert!(!before.0.contains("SEO"), "collections are not in the mirror");
    // A duplicate save (same text) adds its collections to the entry that exists.
    let again = entries(json!([{ "body": cloudflare, "collections": ["SEO", "SaaS"] }]));
    let duplicate = h.text("global", "knowledge_save", again).await;
    assert_matches_re!(duplicate, r"already saved as ke_[a-z0-9]{12} \(not saved again; the collections it is in now\) · in SEO, SaaS");
    assert_eq!(saved_ids(&duplicate), [cloudflare_id.as_str()]);
    // The user ticks Ads on it in the Knowledge tab.
    let ticked = json!({ "collections": [seo["id"], saas["id"], ads["id"]] });
    let (status, body) = h.user("PATCH", &routes::entry(cloudflare_id), Some(ticked)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(mirrored(), before, "the mirror file was not rewritten");
    // …and the Ads chat sees it on its next call.
    assert!(h.text("ads-chat", "knowledge_search", query("cloudflare")).await.contains(cloudflare_id));

    // A profile's collections change: the next call sees it, and manifests are pushed.
    let pushes = h.pushes.get();
    let revised = UpdateSessionProfileRequest {
        revision: ads_expert.revision.clone(),
        settings: Some(ticking(&[&ads, &seo])),
        ..Default::default()
    };
    h.profiles.update(&ads_expert.id, revised).await.unwrap();
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), pushes + 1);
    assert!(h.text("ads-chat", "knowledge_search", query("alternatives pages competitor")).await.contains(alternatives));
    let views = h.get(routes::COLLECTIONS).await;
    let ticking_seo = &row(&views["collections"], &text_of(&seo, "id"))["profiles"];
    assert_eq!(*ticking_seo, json!([{ "id": ads_expert.id, "name": "Ads expert" }]), "the profile cache was refreshed by the event");
    // A profile edit that leaves its collections alone pushes nothing.
    let renaming = UpdateSessionProfileRequest { revision: plain.revision.clone(), name: Some("Plain 2".into()), ..Default::default() };
    let renamed = h.profiles.update(&plain.id, renaming).await.unwrap();
    h.knowledge.settled().await;
    assert_eq!(renamed.name, "Plain 2");
    assert_eq!(h.pushes.get(), pushes + 1);

    // Deletes.
    assert_eq!(h.user("DELETE", &routes::collection(&text_of(&saas, "id")), None).await.0, 204);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), pushes + 2, "a deleted collection pushes the manifests");
    assert_eq!(h.seen_by("global").await.visible_collection_names, ["SEO", "Ads", "Mobile apps"]);
    assert_eq!(h.user("DELETE", &routes::entry(cloudflare_id), None).await.0, 204);
    assert!(!h.text("global", "knowledge_search", query("cloudflare")).await.contains(cloudflare_id));
    assert_eq!(h.refusal("global", "knowledge_get", id(cloudflare_id)).await, "KNOWLEDGE_NOT_FOUND");
    assert_eq!(sync::stat(&mirror).unwrap_err().code(), Some("ENOENT"), "the mirror file goes with the entry");

    // Worker routes: only the indexing chats of the run in flight.
    for who in ["worker", "global", "ads-chat"] {
        assert_eq!(h.refusal(who, "knowledge_worker_next_task", json!({})).await, "KNOWLEDGE_NOT_A_WORKER", "{who}");
        let answer = json!({ "taskId": "t1", "answer": "{}" });
        assert_eq!(h.refusal(who, "knowledge_worker_submit", answer).await, "KNOWLEDGE_NOT_A_WORKER", "{who}");
    }
    // The manifests: knowledge tools by what each chat sees; an indexer gets the two worker tools alone.
    let has = |tools: &[String], name: &str| tools.iter().any(|tool| tool == name);
    let global_tools = h.tools_of("global").await;
    for name in ["knowledge_search", "knowledge_get", "knowledge_save", "knowledge_collections", "knowledge_insights"] {
        assert!(has(&global_tools, name), "{name}");
    }
    assert!(!KNOWLEDGE_WORKER_TOOLS.iter().any(|name| has(&global_tools, name)));
    let plain_tools = h.tools_of("plain-chat").await;
    let can_only_save = has(&plain_tools, "knowledge_save") && !has(&plain_tools, "knowledge_search") && !has(&plain_tools, "knowledge_insights");
    assert!(can_only_save, "a profile that ticks nothing can save, not search");
    assert_eq!(h.tools_of("worker").await, KNOWLEDGE_WORKER_TOOLS);

    // The plugin switch.
    let pushes = h.pushes.get();
    h.plugins.set(false);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), pushes + 1, "switching off pushes the manifests (the tools go)");
    assert_eq!(h.embedders.released.get(), 1, "the embedder is released");
    assert_eq!(h.refusal("global", "knowledge_search", query("budget")).await, "KNOWLEDGE_DISABLED");
    assert_eq!(h.seen_by("global").await, ManifestKnowledge::default());
    assert_eq!(h.tools_of("worker").await, KNOWLEDGE_WORKER_TOOLS, "an indexer keeps only its two tools with the plugin off too");
    assert!(!h.tools_of("global").await.iter().any(|name| name.starts_with("knowledge_")));
    let off = h.get(routes::STATUS).await;
    assert_eq!(off["enabled"], false);
    assert_eq!((&off["linking"]["state"], &off["linking"]["reason"]), (&json!("paused"), &json!("plugin-off")));

    h.plugins.set(true);
    h.knowledge.settled().await;
    assert_eq!(h.pushes.get(), pushes + 2);
    assert_eq!(h.embedders.made.borrow().len(), 1, "the same knowledge base, not reopened");
    assert!(h.text("ads-chat", "knowledge_search", query("budget campaign")).await.contains(learning));
    let on = h.get(routes::STATUS).await;
    assert_eq!((&on["entries"], &on["collections"]), (&json!(3), &json!(3)));
    assert_eq!(on["linking"]["state"], "queued", "the saves wait for the debounce");

    // A linking run: fake myKG, answered through the worker tools.
    let linking = h.linking(MAIN);
    h.clock.advance(20_000).await;
    linked(&linking, 1).await;
    let run = last_run(&linking);
    assert_eq!((&run["outcome"], &run["mode"]), (&json!("ok"), &json!("full")), "{:?}", linking.snapshot());
    let workers = h.workers.sessions.borrow().clone();
    assert!(!workers.is_empty());
    let (next, submit) = (h.worker_tools.next.get(), h.worker_tools.submit.get());
    assert!(next >= 1 && submit >= 4, "{next} {submit}");
    // Each chat's invalid first answer was refused through the tool and redone. A chat that came when the others had taken every task answered
    // nothing (the tasks come from another process, so how many chats find one left is not fixed): it is not counted.
    let answering = workers.iter().filter(|worker| !worker.seen_instructions.borrow().is_empty());
    let refusals: Vec<i64> = answering.map(|worker| worker.refused.get()).collect();
    assert!(refusals.iter().all(|&refused| refused == 1), "{refusals:?}");
    assert_eq!(h.worker_tools.refused.get(), refusals.len());
    assert!(workers[0].seen_instructions.borrow()[1..].iter().any(Option::is_none), "instructions are sent once per step and chat");
    h.knowledge.settled().await;
    let status = h.get(routes::STATUS).await;
    assert_eq!((&status["concepts"], &status["linking"]["state"]), (&json!(3), &json!("idle")));
    // The concepts are searchable, scoped like their entries.
    let concept_hits = h.text("ads-chat", "knowledge_search", query("learning phase budget cap")).await;
    assert!(concept_hits.contains("concept tactic-learningphase \"Learning phase budget cap\" (Tactic)"), "{concept_hits}");
    assert!(concept_hits.contains(&format!("entries {learning}")), "{concept_hits}");
    let screenshots = || query("outcome-first store screenshots");
    let hidden = h.text("ads-chat", "knowledge_search", screenshots()).await;
    assert!(!hidden.contains("tactic-storescreenshots"), "a concept only a hidden entry supports is hidden");
    assert!(h.text("global", "knowledge_search", screenshots()).await.contains("concept tactic-storescreenshots"));
    let concept = h.text("ads-chat", "knowledge_get", id("tactic-learningphase")).await;
    assert!(concept.starts_with("concept tactic-learningphase \"Learning phase budget cap\" (Tactic)"), "{concept}");
    assert!(concept.contains(learning));
    let entry = h.text("ads-chat", "knowledge_get", id(learning)).await;
    assert!(entry.contains("Concepts: Learning phase budget cap (Tactic) [tactic-learningphase]"), "{entry}");
    assert!(!entry.lines().nth(1).unwrap().contains("linking pending"), "the entry is linked");
    // The run's worker chats are refused once it is over.
    assert_eq!(h.refusal(&workers[0].id, "knowledge_worker_next_task", json!({})).await, "KNOWLEDGE_NOT_A_WORKER");
    h.close().await;
}

/// Two collections, SEO and Ads, and three chats: "global", "ads-chat" on a profile that ticks Ads, "plain-chat" on one that ticks nothing.
async fn seo_and_ads() -> (Harness, Value, Value) {
    let h = Harness::new().await;
    let (seo, ads) = (h.collection("SEO", None).await, h.collection("Ads", None).await);
    let (ads_only, plain) = (h.profile("Ads only", &[&ads], &[]).await, h.profile("Plain", &[], &[]).await);
    h.knowledge.settled().await;
    h.open("global", None);
    h.open("ads-chat", Some(&ads_only));
    h.open("plain-chat", Some(&plain));
    (h, seo, ads)
}

/// knowledge_update and knowledge_delete end to end: edits by collection name, clearing a field, visibility, per-id delete outcomes, and who is advertised them
#[rt::test]
async fn knowledge_update_and_knowledge_delete_end_to_end() {
    let (h, ..) = seo_and_ads().await;
    let playbook = json!({
        "body": "Playbook v1: boost proven posts with paid reach.", "title": "Playbook v1", "author": "Claude", "handle": "claude", "collections": ["SEO"]
    });
    let rows = json!([
        playbook,
        entry("Learning phase", "Cap the daily budget while a campaign learns.", "Ads"),
        entry("Answer first", "Search pages answer the question in the first 100 words.", "SEO"),
    ]);
    let [playbook, learning, answer] = &saved(&h.text("global", "knowledge_save", entries(rows)).await);

    // An edit in place: collections by name (any case), text, title; the next read shows it.
    let edit = json!({ "id": playbook, "title": "Playbook v2", "body": "Playbook v2: organic only.", "collections": ["seo", "Ads"] });
    let edited = h.text("global", "knowledge_update", edit).await;
    assert!(edited.starts_with("Updated title, body, collections.\n"), "{edited}");
    assert!(edited.contains("in SEO, Ads"), "{edited}");
    // The citation carries the new title.
    assert_matches_re!(edited, r"cite: \[Playbook v2 · @claude\]\(orquester-knowledge:entry\/ke_");
    let read = h.text("ads-chat", "knowledge_get", id(playbook)).await;
    assert!(read.ends_with("Playbook v2: organic only."), "{read}");
    assert!(read.contains("Claude (@claude)"), "{read}");
    let hits = h.text("global", "knowledge_search", query("organic only playbook")).await;
    assert!(hits.contains(playbook), "the new text is searchable");
    // null clears a metadata field.
    h.text("global", "knowledge_update", json!({ "id": playbook, "author": null, "handle": null })).await;
    let read = h.text("global", "knowledge_get", id(playbook)).await;
    let line = read.lines().nth(1).unwrap();
    assert!(!line.contains("Claude") && !line.contains("@claude"), "{line}");
    let nowhere = json!({ "id": playbook, "collections": ["Nope"] });
    assert_eq!(h.refusal("global", "knowledge_update", nowhere).await, "KNOWLEDGE_UNKNOWN_COLLECTION");
    assert_eq!(h.refusal("global", "knowledge_update", id(playbook)).await, "INVALID_ARGUMENT");

    // A chat edits and deletes only what it can see: an SEO-only entry is unknown to the Ads chat.
    assert_eq!(h.refusal("ads-chat", "knowledge_update", json!({ "id": answer, "title": "x" })).await, "KNOWLEDGE_NOT_FOUND");
    assert_eq!(h.refusal("ads-chat", "knowledge_delete", ids(&[answer])).await, "KNOWLEDGE_NOT_FOUND");
    let mixed = h.text("ads-chat", "knowledge_delete", ids(&[learning, answer, learning])).await;
    assert!(mixed.starts_with("Deleted 1 entry; 1 not deleted."), "{mixed}");
    assert!(mixed.contains(&format!("- deleted {learning} \"Learning phase\"")), "{mixed}");
    assert!(mixed.contains(&format!("- not deleted {answer}: No such entry.")), "{mixed}");
    assert_eq!(h.refusal("global", "knowledge_get", id(learning)).await, "KNOWLEDGE_NOT_FOUND");
    let untouched = h.text("global", "knowledge_get", id(answer)).await;
    assert!(untouched.ends_with("Search pages answer the question in the first 100 words."), "the hidden entry is untouched");

    // Advertised with search and get: to a chat that sees a collection, not to one that sees none.
    let (global, plain) = (h.tools_of("global").await, h.tools_of("plain-chat").await);
    for name in ["knowledge_update", "knowledge_delete"] {
        assert!(global.iter().any(|tool| tool == name) && !plain.iter().any(|tool| tool == name), "{name}");
    }
    assert!(plain.iter().any(|tool| tool == "knowledge_save"));
    h.close().await;
}

/// knowledge_merge end to end: a hidden id refuses the whole merge; the kept entry gets every collection, the rest leave search; who is advertised it
#[rt::test]
async fn knowledge_merge_end_to_end() {
    let (h, seo, ads) = seo_and_ads().await;
    let save = async |row: Value| -> String {
        let [id] = saved(&h.text("global", "knowledge_save", entries(json!([row]))).await);
        id
    };
    let first = &save(entry("Learning phase", "Cap the daily budget while a campaign learns.", "Ads")).await;
    let second = &save(entry("Comparison pages", "Comparison pages win high-intent searches every time.", "SEO")).await;

    // The Ads chat cannot see the SEO entry: the merge is refused and nothing changes.
    assert_eq!(h.refusal("ads-chat", "knowledge_merge", ids(&[first, second])).await, "KNOWLEDGE_NOT_FOUND");
    assert!(h.text("global", "knowledge_get", id(second)).await.ends_with("Comparison pages win high-intent searches every time."));
    assert_eq!(h.get(&routes::entry(first)).await["entry"]["collections"], json!([ads["id"]]));

    // The whole-base chat merges: the kept entry gets both collections and the combined text.
    let combined = "Cap the budget while learning; comparison pages win high-intent searches.";
    h.text("global", "knowledge_merge", json!({ "ids": [second, first], "keep": first, "body": combined })).await;
    assert_eq!(h.get(&routes::entry(first)).await["entry"]["collections"], json!([ads["id"], seo["id"]]));
    assert_eq!(h.refusal("global", "knowledge_get", id(second)).await, "KNOWLEDGE_NOT_FOUND");
    let hits = h.text("global", "knowledge_search", query("comparison pages high-intent")).await;
    assert!(!hits.contains(second), "the deleted entry left search");
    let kept = h.text("ads-chat", "knowledge_get", id(first)).await;
    assert!(kept.ends_with("comparison pages win high-intent searches."), "still visible where it was");

    assert!(h.tools_of("global").await.iter().any(|tool| tool == "knowledge_merge"));
    assert!(!h.tools_of("plain-chat").await.iter().any(|tool| tool == "knowledge_merge"));
    h.close().await;
}

/// several graphs end to end: a private graph exists only for the chats whose profile selects it, and nothing crosses between graphs
#[rt::test]
async fn several_graphs_end_to_end() {
    let h = Harness::new().await;

    // The knowledge base as it always was is the default graph, open.
    let start = h.get(routes::GRAPHS).await;
    let [main] = list(&start["graphs"]) else { panic!("one graph: {start}") };
    let shown = json!([main["id"], main["name"], main["root"], main["globalChats"]]);
    assert_eq!(shown, json!([MAIN, "Main", true, true]));
    assert_eq!(start["defaultGraphId"], MAIN);
    let seo = h.collection("SEO", None).await;

    // A new graph is private.
    let described = json!({
        "name": "Legal", "description": "Company legal documents.", "subject": "Contracts and bylaws: parties, obligations, dates."
    });
    let legal = h.made(routes::GRAPHS, described).await;
    assert_eq!(json!([legal["root"], legal["globalChats"], legal["entries"]]), json!([false, false, 0]));
    assert_eq!(h.user("POST", routes::GRAPHS, Some(json!({ "name": "legal" }))).await.0, 409, "graph names are unique");
    let legal_id = &text_of(&legal, "id");
    h.collection("Contracts", Some(legal_id)).await;
    h.knowledge.settled().await;

    // Chats: no profile, a profile that sees Legal whole, one that sees both, one of Main only.
    let legal_expert = h.profile("Legal expert", &[], &[&legal]).await;
    let counsel = h.profile("Counsel", &[&seo], &[&legal]).await;
    let seo_expert = h.profile("SEO expert", &[&seo], &[]).await;
    h.knowledge.settled().await;
    h.open("global", None);
    h.open("legal-chat", Some(&legal_expert));
    h.open("counsel-chat", Some(&counsel));
    h.open("seo-chat", Some(&seo_expert));

    // A chat that searches one graph reads exactly as with the single knowledge base: no graph is named.
    let sees = |name: &str| ManifestKnowledge {
        enabled: true,
        searchable: true,
        visible_collection_names: vec![name.into()],
        ..Default::default()
    };
    assert_eq!(h.seen_by("global").await, sees("SEO"));
    assert_eq!(h.seen_by("legal-chat").await, sees("Contracts"));
    let named = |name: &str, collection: &str| KnowledgeGraphNames { name: name.into(), collections: vec![collection.into()] };
    assert_eq!(h.seen_by("counsel-chat").await.graphs, Some(vec![named("Main", "SEO"), named("Legal", "Contracts")]));

    // Saving: each chat's own graph, with no graph named.
    let agreement = "The supplier shall deliver the service; either party pays a termination fee of 12,000 EUR when it ends the agreement early.";
    let contract = json!({ "body": agreement, "title": "Supplier agreement", "kind": "contract", "collections": ["Contracts"] });
    let [contract_id] = &saved(&h.text("legal-chat", "knowledge_save", entries(json!([contract]))).await);
    let pages = entry("Alternatives pages", "Alternatives pages: one page per competitor with honest comparison tables.", "SEO");
    let [pages_id] = &saved(&h.text("global", "knowledge_save", entries(json!([pages]))).await);
    // Each entry is in its own graph's directory, and only there.
    let legal_dir = knowledge_graph_dir(&h.appdir, legal_id);
    assert_eq!(sync::readdir(&knowledge_entries_dir(&h.appdir, None)).unwrap(), [format!("{pages_id}.md")]);
    assert_eq!(sync::readdir(&knowledge_entries_dir(&h.appdir, Some(&legal_dir))).unwrap(), [format!("{contract_id}.md")]);
    // The same text may be saved in two graphs: duplicates are per graph.
    let copy = json!({ "graph": "Main", "entries": [entry("Supplier agreement", agreement, "SEO")] });
    let [copy_id] = &saved(&h.text("counsel-chat", "knowledge_save", copy).await);
    assert_ne!(copy_id, contract_id, "saved again in Main, not reported as a duplicate of Legal's");

    // A chat that does not see the private graph never learns it exists.
    for chat in ["global", "seo-chat", "stranger"] {
        assert_eq!(h.graphs(Some(chat)).await, ["Main"], "{chat}");
        let hits = h.text(chat, "knowledge_search", query("supplier termination fee agreement")).await;
        assert!(!hits.contains(contract_id), "{chat}: {hits}");
        let listed = h.text(chat, "knowledge_collections", json!({})).await;
        assert!(!listed.contains("Legal") && !listed.contains("Contracts"), "{chat}: {listed}");
        // By id, by graph name and by graph id: all answered exactly like something that does not exist.
        assert_eq!(h.refusal(chat, "knowledge_get", id(contract_id)).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
        assert_eq!(h.refusal(chat, "knowledge_delete", ids(&[contract_id])).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
        let mine = json!({ "id": contract_id, "title": "Mine now" });
        assert_eq!(h.refusal(chat, "knowledge_update", mine).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
        let unknown = h.refused(chat, "knowledge_search", query_in("No such graph", "supplier")).await;
        for graph in ["Legal", legal_id] {
            assert_eq!(h.refused(chat, "knowledge_search", query_in(graph, "supplier")).await, unknown, "{chat} {graph}");
        }
        let sneaked = json!({ "graph": "Legal", "entries": [entry("t", "x y z", "Contracts")] });
        assert_eq!(h.refused(chat, "knowledge_save", sneaked).await, unknown, "{chat}");
        assert_eq!(h.refusal(chat, "knowledge_insights", json!({ "graph": "Legal" })).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
    }
    // …while the chat that sees it reads it.
    h.text("legal-chat", "knowledge_get", id(contract_id)).await;

    // The chat that sees Legal whole: searched with no graph named; Main is known for saving only.
    let hits = h.text("legal-chat", "knowledge_search", query("termination fee supplier")).await;
    assert!(hits.contains(contract_id) && !hits.contains(pages_id) && !hits.contains(copy_id), "{hits}");
    let listed = h.text("legal-chat", "knowledge_collections", json!({})).await;
    assert!(listed.contains("Graph \"Main\" (save only: this chat does not search it)"), "{listed}");
    assert!(listed.contains("Graph \"Legal\": Company legal documents.\n1 collection, 1 entries"), "{listed}");
    // An open graph's entry is still hidden from a chat that selects none of its collections.
    assert_eq!(h.refusal("legal-chat", "knowledge_get", id(pages_id)).await, "KNOWLEDGE_NOT_FOUND");

    // A chat that searches two graphs names the one it means.
    let (code, message) = h.refused("counsel-chat", "knowledge_search", query("termination fee")).await;
    assert_eq!(code, "KNOWLEDGE_INVALID");
    assert!(message.contains("Name the knowledge graph (graph): Main, Legal."), "{message}");
    let in_legal = h.text("counsel-chat", "knowledge_search", query_in("legal", "termination fee supplier")).await;
    assert!(in_legal.contains(contract_id) && !in_legal.contains(copy_id), "{in_legal}");
    let in_main = h.text("counsel-chat", "knowledge_search", query_in(MAIN, "termination fee supplier")).await;
    assert!(in_main.contains(copy_id) && !in_main.contains(contract_id), "{in_main}");
    // An entry id names its graph: no `graph` needed to read, edit or delete it.
    assert!(h.text("counsel-chat", "knowledge_get", id(contract_id)).await.contains("Supplier agreement"));
    let relabel = json!({ "id": contract_id, "kind": "agreement" });
    assert!(h.text("counsel-chat", "knowledge_update", relabel).await.contains("agreement"));
    // An id no graph holds answers like one a hidden graph holds: never "name the graph".
    let nowhere = "ke_zzzzzzzzzzzz";
    assert_eq!(h.refusal("counsel-chat", "knowledge_get", id(nowhere)).await, "KNOWLEDGE_NOT_FOUND");
    assert_eq!(h.refused("global", "knowledge_get", id(nowhere)).await, h.refused("global", "knowledge_get", id(contract_id)).await);
    // Nothing crosses between graphs: no merge, no search by example.
    assert_eq!(h.refusal("counsel-chat", "knowledge_merge", ids(&[contract_id, copy_id])).await, "KNOWLEDGE_NOT_FOUND");
    let example = json!({ "similarTo": [contract_id], "graph": "Main" });
    assert!(!h.refusal("counsel-chat", "knowledge_search", example).await.is_empty());

    // The user's routes, per graph; an older client's (no graph) are the default graph's.
    let entries_of = async |graph: Option<&str>| sorted(pluck(&h.get(&with_knowledge_graph(routes::ENTRIES, graph)).await["entries"], "id"));
    let in_default = sorted(vec![copy_id.clone(), pages_id.clone()]);
    assert_eq!(entries_of(None).await, in_default);
    assert_eq!(entries_of(Some(legal_id)).await, [contract_id.as_str()]);
    let status = h.status(legal_id).await;
    assert_eq!(json!([status["graphId"], status["entries"], status["collections"]]), json!([legal_id, 1, 1]));
    let status = h.get(routes::STATUS).await;
    assert_eq!(json!([status["graphId"], status["entries"]]), json!([MAIN, 2]));
    // Events: the default graph's as the events an older client knows, every other graph's as their own.
    h.knowledge.settled().await;
    let told = |r#type: &str, graph: &str| {
        let graphs = h.events.of(r#type, "graphId");
        assert!(graphs.iter().all(|id| *id == graph), "{type}: {graphs:?}");
        !graphs.is_empty()
    };
    assert!(told(KNOWLEDGE_CHANGED_EVENT, MAIN));
    assert!(told(KNOWLEDGE_GRAPH_CHANGED_EVENT, legal_id));
    told(KNOWLEDGE_STATUS_EVENT, MAIN);
    assert!(told(KNOWLEDGE_GRAPH_STATUS_EVENT, legal_id));

    // The switch: opening Legal to chats without a profile takes effect on the next call.
    let pushes = h.pushes.get();
    let open_to_all = async |on: bool| h.user("PATCH", &routes::graph_item(legal_id), Some(json!({ "globalChats": on }))).await.0;
    assert_eq!(open_to_all(true).await, 200);
    assert!(h.pushes.get() > pushes, "the chats' manifests are pushed");
    assert_eq!(h.graphs(Some("global")).await, ["Main", "Legal"]);
    assert!(h.text("global", "knowledge_search", query_in("Legal", "termination fee supplier")).await.contains(contract_id));
    assert_eq!(open_to_all(false).await, 200);
    assert_eq!(h.refusal("global", "knowledge_search", query_in("Legal", "termination fee")).await, "KNOWLEDGE_NOT_FOUND");

    // Deleting a graph removes that graph only.
    assert_eq!(h.user("DELETE", &routes::graph_item(legal_id), None).await.0, 204);
    assert!(!exists(&legal_dir));
    assert_eq!(h.graphs(None).await, ["Main"]);
    assert_eq!(entries_of(None).await, in_default, "the other graph is untouched");
    assert!(sync::readdir(&knowledge_graph_plugin_dir(&h.appdir)).unwrap().contains(&"entries".to_owned()));
    assert_eq!(h.refusal("counsel-chat", "knowledge_get", id(contract_id)).await, "KNOWLEDGE_NOT_FOUND");
    // The profile's stale selection is ignored: one graph left, so no graph need be named.
    assert!(h.text("counsel-chat", "knowledge_search", query("alternatives pages competitor")).await.contains(pages_id));
    assert_eq!(h.user("DELETE", &routes::graph_item(MAIN), None).await.0, 400, "the last graph cannot be deleted");
    assert_eq!(h.user("PATCH", &routes::graph_item(legal_id), Some(json!({ "name": "Gone" }))).await.0, 404);
    h.close().await;
}

/// one graph links at a time: a second graph's run waits behind the first, says so, and runs when it is done
#[rt::test]
async fn one_graph_links_at_a_time_and_a_second_one_waits_behind_it() {
    let h = Harness::new().await;
    let legal = &text_of(&h.made(routes::GRAPHS, json!({ "name": "Legal", "globalChats": true })).await, "id");
    for graph in [MAIN, legal] {
        h.collection("Notes", Some(graph)).await;
    }
    h.open("global", None);
    let save = async |graph: &str, row: Value| h.text("global", "knowledge_save", json!({ "graph": graph, "entries": [row] })).await;
    save("Main", entry("Alternatives pages", "Alternatives pages: one page per competitor.", "Notes")).await;
    save("Legal", entry("Supplier agreement", "The supplier shall deliver the service.", "Notes")).await;
    let (main_linking, legal_linking) = (h.linking(MAIN), h.linking(legal));
    assert!(!Rc::ptr_eq(&main_linking, &legal_linking), "each graph has its own linking");

    // Both debounces end at the same moment.
    h.clock.advance(20_000).await;
    let both = [main_linking.clone(), legal_linking.clone()];
    until(&[&main_linking, &legal_linking], move || both.iter().all(|linking| runs_over(linking) > 0)).await;

    for linking in [&main_linking, &legal_linking] {
        assert_eq!(last_run(linking)["outcome"], "ok", "{:?}", linking.snapshot());
    }
    assert_eq!(h.mykg.most.get(), 1, "two graphs never ran myKG at the same time");
    // Their worker chats belonged to different runs, one after the other.
    let runs: std::collections::HashSet<String> = h.workers.sessions.borrow().iter().map(|session| session.run_id.clone()).collect();
    assert_eq!(runs.len(), 2);
    // While it waited, the second graph's status named the graph it waited behind.
    h.knowledge.settled().await;
    let events = h.events.0.borrow().clone();
    let statuses = events.iter().filter(|(kind, _)| kind == KNOWLEDGE_STATUS_EVENT || kind == KNOWLEDGE_GRAPH_STATUS_EVENT);
    let waited: Vec<&Value> = statuses
        .map(|(_, status)| status)
        .filter(|status| status["linking"]["state"] == "queued" && status["linking"].get("behind").is_some())
        .collect();
    assert!(!waited.is_empty(), "a waiting graph says which graph it waits behind");
    for status in waited {
        assert_ne!(status["linking"]["behind"]["graphId"], status["graphId"]);
    }
    // Each graph has its own concepts.
    assert_eq!(h.status(MAIN).await["concepts"], 1);
    assert_eq!(h.status(legal).await["concepts"], 1);
    h.close().await;
}

/// A zip's files as text, read from memory.
async fn unzipped(data: &[u8]) -> HashMap<String, String> {
    let zip = zip_js::from_buffer(Bytes::copy_from_slice(data), ZipOptions::default()).await.unwrap();
    let mut files = HashMap::new();
    let mut found = zip.each_entry().unwrap();
    while let Some(entry) = found.next().await.unwrap() {
        let mut content = Vec::new();
        let mut stream = zip.open_read_stream(&entry, ReadStreamOptions::default()).await.unwrap();
        while let Some(chunk) = stream.next().await {
            content.extend_from_slice(&chunk.unwrap());
        }
        files.insert(entry.file_name.clone(), String::from_utf8_lossy(&content).into_owned());
    }
    files
}

const BINARY: &str = "application/octet-stream";

/// a graph file end to end: exported on one server, it imports on another as a new private graph that answers at once, links nothing again, and links only what is saved after
#[rt::test]
async fn a_graph_file_exported_on_one_server_imports_on_another_as_a_new_private_graph() {
    // The source server: "Main" linked, "Legal" (its own subject) saved and not linked yet.
    let a = Harness::new().await;
    let described =
        json!({ "name": "Legal", "description": "Company legal documents.", "subject": "Contracts: parties, obligations, dates." });
    let legal_a = a.made(routes::GRAPHS, described).await;
    let legal_id = &text_of(&legal_a, "id");
    let notes = a.collection("Notes", Some(MAIN)).await;
    a.collection("Notes", Some(legal_id)).await;
    let author = a.profile("Author", &[], &[&json!({ "id": MAIN }), &legal_a]).await;
    let author_chat = "chat-7f3a2c";
    a.open(author_chat, Some(&author));
    let rows = json!([
        entry("Alternatives pages", "Alternatives pages: one page per competitor with honest comparison tables.", "Notes"),
        entry("Screenshots", "Screenshots: lead with the outcome, not the feature list.", "Notes"),
    ]);
    let main_ids: [String; 2] = saved(&a.text(author_chat, "knowledge_save", json!({ "graph": "Main", "entries": rows })).await);
    let agreement = entry("Supplier agreement", "The supplier shall deliver the service.", "Notes");
    let [_] = saved(&a.text(author_chat, "knowledge_save", json!({ "graph": "Legal", "entries": [agreement] })).await);
    // Saved and not linked yet: it exports as its documents, to be linked where it lands.
    let (legal_name, legal_file) = a.export(legal_id).await;
    assert_eq!(legal_name, "Legal.orquester-graph.zip");
    let linking_a = a.linking(MAIN);
    a.clock.advance(20_000).await;
    linked(&linking_a, 1).await;
    linked(&a.linking(legal_id), 1).await;
    assert_eq!(last_run(&linking_a)["outcome"], "ok", "{:?}", linking_a.snapshot());
    // Its entries are then linked once more with their neighbours as context (phase 2): the graph is settled after that.
    a.clock.advance(20_000).await;
    linked(&linking_a, 2).await;
    let settled = linking_a.snapshot();
    assert_eq!((last_run(&linking_a)["outcome"].as_str(), &settled.relink), (Some("ok"), &Some(None)), "{settled:?}");
    a.knowledge.settled().await;
    let source_status = a.status(MAIN).await;
    assert_eq!(source_status["concepts"], 2);
    let state = parse(&sync::read_file_to_string(&knowledge_state_path(&a.appdir, None)).unwrap()).unwrap();
    let session = text_of(&state, "session");

    let (main_name, main_file) = a.export(MAIN).await;
    assert_eq!(main_name, "Main.orquester-graph.zip");
    assert!(a.scratch().await.is_empty(), "the export left nothing on the server");
    // Nothing of the source server is in the file: not its directory, not the chat that saved, not its runs.
    let zipped = unzipped(&main_file).await;
    for (name, content) in &zipped {
        assert!(!content.contains(&a.appdir), "{name} names the server's directory");
        assert!(!content.contains(author_chat), "{name} names the saving chat");
    }
    assert!(zipped.contains_key(&format!("mykg/mykg_sessions/{session}/output/nodes.jsonl")));
    let internal = re!(r"raw_input_folder|working_directory|run\.log|graph\.json|^index\/|^mykg\/input\/");
    assert!(!zipped.keys().any(|name| internal.test(name)), "{:?}", zipped.keys());
    // Exporting changed nothing: the graph still answers, and its next save still links as an update.
    assert_eq!(a.status(MAIN).await, source_status);

    // The receiving server.
    let b = Harness::new().await;
    // A profile here already ticks the collection's id as the source server knows it (the same graph was imported before and deleted, or the
    // profile itself came from the source server).
    let stale = b.profile("Stale", &[&notes], &[]).await;
    b.open("stale-chat", Some(&stale));
    let (status, done) = b.import(routes::GRAPH_IMPORT, &main_file, BINARY).await;
    assert_eq!(status, 201, "{done}");
    let imported = &done["graph"];
    let shown = ["name", "root", "globalChats", "prompts", "subject", "profiles", "error"].map(|field| imported[field].clone());
    assert_eq!(json!(shown), json!(["Main (2)", false, false, "original", "", [], null]));
    let imported_id = &text_of(imported, "id");
    assert_ne!(imported_id, MAIN);
    assert_eq!(done["imported"], json!({ "entries": 2, "collections": 1, "concepts": 2 }));
    assert_eq!(b.graphs(None).await, ["Main", "Main (2)"]);
    assert!(b.scratch().await.is_empty(), "the upload and the unpacked file are gone");
    assert!(b.events.0.borrow().iter().any(|(kind, _)| kind == KNOWLEDGE_GRAPHS_EVENT), "open clients are told there is a new graph");
    // It keeps the prompts it was built with, though it is not this server's root graph.
    assert!(!b.neutral_prompts.borrow()[imported_id]);
    // It answers at once, concepts included.
    let status = b.status(imported_id).await;
    assert_eq!(json!([status["entries"], status["collections"], status["concepts"]]), json!([2, 1, 2]));
    let arrived = b.get(&with_knowledge_graph(routes::ENTRIES, Some(imported_id))).await["entries"].clone();
    assert_eq!(sorted(pluck(&arrived, "id")), sorted(main_ids.to_vec()));
    for entry in list(&arrived) {
        let from = &entry["savedFrom"];
        assert!(entry["linkState"] == "linked" && from["by"] == "agent" && from.get("sessionId").is_none(), "{entry}");
    }
    // No chat sees it until its owner says who does.
    b.open("global", None);
    b.knowledge.settled().await;
    for chat in ["global", "stale-chat"] {
        assert_eq!(b.refusal(chat, "knowledge_get", id(&main_ids[0])).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
        assert_eq!(b.refusal(chat, "knowledge_search", query_in("Main (2)", "screenshots")).await, "KNOWLEDGE_NOT_FOUND", "{chat}");
    }
    // …not even the profile that ticked its collection where it came from: here it has a new id.
    let collections = b.collections(imported_id).await;
    assert_eq!((pluck(&collections, "name"), &collections[0]["entryCount"]), (vec!["Notes".to_owned()], &json!(2)));
    assert_ne!(collections[0]["id"], notes["id"]);
    let partner = b.profile("Partner", &[], &[imported]).await;
    b.open("partner-chat", Some(&partner));
    b.knowledge.settled().await;
    let hits = b.text("partner-chat", "knowledge_search", query("outcome-first store screenshots")).await;
    assert!(hits.contains("concept tactic-storescreenshots \"Outcome-first store screenshots\" (Tactic)"), "{hits}");

    // The source server's runs and token count did not travel.
    let linking_b = b.linking(imported_id);
    let snapshot = to_value(&linking_b.snapshot());
    assert_eq!((&snapshot["recentRuns"], &snapshot["tokens"]["total"]), (&json!([]), &json!({ "in": 0, "out": 0 })));
    // However long it sits, nothing of it is linked again; a document saved after the import is linked on top. So the first and only myKG run it
    // ever has here updates the same session, for that document alone.
    b.clock.advance(5 * 60_000).await;
    let learning = entry("Ads learning phase", "Ads learning phase: cap the budget until the campaign exits learning.", "Notes");
    b.text("partner-chat", "knowledge_save", entries(json!([learning]))).await;
    b.clock.advance(20_000).await;
    linked(&linking_b, 1).await;
    assert_last_run(&linking_b, "update", 1);
    assert_eq!(last_run(&linking_b)["tasks"], 1);
    assert_eq!(linking_b.snapshot().recent_runs.len(), 1);
    let input = knowledge_mykg_input_dir(&b.appdir, Some(&knowledge_graph_dir(&b.appdir, imported_id)));
    assert_eq!(b.mykg_runs(imported_id), [json!(["extract-graph", input, "--session", session, "--update"])]);
    b.knowledge.settled().await;
    assert_eq!(b.status(imported_id).await["concepts"], 3);
    let hits = b.text("partner-chat", "knowledge_search", query("learning phase budget cap")).await;
    assert!(hits.contains("concept tactic-learningphase"), "{hits}");

    // A graph file is imported once.
    let (status, again) = b.import(routes::GRAPH_IMPORT, &main_file, BINARY).await;
    assert_eq!((status, &again["code"]), (409, &json!("KNOWLEDGE_GRAPH_EXISTS")));
    assert!(text_of(&again, "message").contains("\"Main (2)\""), "{again}");
    let (status, at_home) = a.import(routes::GRAPH_IMPORT, &main_file, BINARY).await;
    assert_eq!(status, 409, "nor on the server it came from, while the graph is there");
    assert!(text_of(&at_home, "message").contains("\"Main\""), "{at_home}");

    // What is no graph file is refused, and a refusal leaves everything as it was.
    let (status, garbage) = b.import(routes::GRAPH_IMPORT, b"these are my notes", BINARY).await;
    assert_eq!((status, &garbage["code"]), (400, &json!("KNOWLEDGE_INVALID")));
    assert_eq!(b.import(routes::GRAPH_IMPORT, &main_file, "application/json").await.0, 415);
    assert_eq!(b.graphs(None).await, ["Main", "Main (2)"]);
    assert!(b.scratch().await.is_empty() && a.scratch().await.is_empty());
    assert_eq!(b.status(imported_id).await["concepts"], 3, "the graph already there is untouched");

    // A graph that was never linked: its documents arrive, with its subject, and are linked here.
    let (status, legal) = b.import(routes::GRAPH_IMPORT, &legal_file, BINARY).await;
    assert_eq!(status, 201, "{legal}");
    let shown = ["name", "description", "subject", "prompts", "globalChats"].map(|field| legal["graph"][field].clone());
    assert_eq!(json!(shown), json!(["Legal", "Company legal documents.", "Contracts: parties, obligations, dates.", "neutral", false]));
    assert_eq!(legal["imported"], json!({ "entries": 1, "collections": 1, "concepts": 0 }));
    let legal_id = &text_of(&legal["graph"], "id");
    assert!(b.neutral_prompts.borrow()[legal_id]);
    let legal_linking = b.linking(legal_id);
    b.clock.advance(3 * 60_000).await;
    linked(&legal_linking, 1).await;
    // The first of its runs: within those minutes it may have linked its document once more, as below.
    let first = to_value(&legal_linking.snapshot().recent_runs.last());
    assert_eq!((&first["outcome"], &first["mode"], &first["entries"]), (&json!("ok"), &json!("full"), &json!(1)));
    b.knowledge.settled().await;
    assert_eq!(b.status(legal_id).await["concepts"], 1);
    // Meanwhile the first imported graph linked its new document once more with its neighbours as context, as any graph does: that document
    // alone, never the ones that arrived linked.
    linked(&linking_b, 2).await;
    assert_last_run(&linking_b, "update", 1);
    a.close().await;
    b.close().await;
}

/// Every run of a graph's linking is over (the saves' run, and the re-link with context that follows it).
async fn settle(server: &Harness, linking: &Rc<KnowledgeLinkingService>) {
    let idle = |linking: &KnowledgeLinkingService| linking.status() == KnowledgeLinkingState::Idle;
    for _ in 0..6 {
        server.knowledge.settled().await;
        if idle(linking) {
            return;
        }
        // The debounce ends; wait for the run it starts to be over (or for nothing to be left to run).
        let (done, watched) = (runs_over(linking), linking.clone());
        server.clock.advance(20_000).await;
        until(&[linking], move || runs_over(&watched) > done || idle(&watched)).await;
    }
    panic!("linking did not settle: {:?}", linking.snapshot().linking);
}

/// The titles of the documents of one side of a preview.
fn titles(documents: &Value) -> Vec<String> {
    pluck(&documents["items"], "title")
}

/// updating a copy from a newer graph file end to end: the preview says what changed on each side, keep-own updates it and links only its own documents, mirror makes it the file
#[rt::test]
async fn updating_a_copy_from_a_newer_graph_file() {
    let entries_of = async |server: &Harness, graph: &str| {
        let url = format!("{}&limit=200", with_knowledge_graph(routes::ENTRIES, Some(graph)));
        server.get(&url).await["entries"].clone()
    };
    let titled = async |server: &Harness, graph: &str| sorted(pluck(&entries_of(server, graph).await, "title"));
    let offering = format!("{}?offerUpdate=1", routes::GRAPH_IMPORT);
    let offer = async |server: &Harness, file: &[u8]| {
        let (status, body) = server.import(&offering, file, BINARY).await;
        assert_eq!(status, 200, "{body}");
        body["update"].clone()
    };

    // The source: "Main", linked, exported.
    let a = Harness::new().await;
    let notes = a.collection("Notes", None).await;
    a.open("author", None);
    let rows = json!([
        entry("Pricing page teardown", "Annual plans should be 20% cheaper than monthly.\n\nShow prices per month.", "Notes"),
        entry("Onboarding checklist", "Onboarding checklist: three steps, one of them optional.", "Notes"),
        entry("Cold email templates", "Cold email templates: short, one question, no links.", "Notes"),
    ]);
    let [pricing, onboarding, cold] = &saved(&a.text("author", "knowledge_save", entries(rows)).await);
    let linking_a = a.linking(MAIN);
    settle(&a, &linking_a).await;
    let (_, first) = a.export(MAIN).await;

    // The partner imports it, and works in the copy.
    let b = Harness::new().await;
    let (status, imported) = b.import(&offering, &first, BINARY).await;
    assert_eq!(status, 201, "{imported}");
    let copy = &imported["graph"];
    let copy_id = &text_of(copy, "id");
    let in_copy = |url: &str| with_knowledge_graph(url, Some(copy_id));
    let collections = b.collections(copy_id).await;
    let copy_notes = list(&collections).iter().find(|collection| collection["name"] == "Notes").expect("the copy's Notes");
    // An Agent Profile that selects the copy's "Notes", and one that sees the whole copy.
    let notes_fan = b.profile("Notes fan", &[copy_notes], &[]).await;
    let partner = b.profile("Partner", &[], &[copy]).await;
    b.open("notes-chat", Some(&notes_fan));
    b.open("partner-chat", Some(&partner));
    let mine = b.made(&in_copy(routes::COLLECTIONS), json!({ "name": "Mine", "description": "The partner's." })).await;
    let call = entry("Agency call", "Call notes: the agency wants a revenue share.", "Mine");
    let [own] = &saved(&b.text("partner-chat", "knowledge_save", entries(json!([call]))).await);
    // The partner files the source's pricing teardown into their own collection, edits the onboarding checklist, deletes the cold emails.
    let filed = json!({ "collections": [copy_notes["id"], mine["id"]] });
    assert_eq!(b.user("PATCH", &in_copy(&routes::entry(pricing)), Some(filed)).await.0, 200);
    let ours = json!({ "title": "Onboarding checklist (ours)" });
    assert_eq!(b.user("PATCH", &in_copy(&routes::entry(onboarding)), Some(ours)).await.0, 200);
    assert_eq!(b.user("DELETE", &in_copy(&routes::entry(cold)), None).await.0, 204);
    let copy_linking = b.linking(copy_id);
    settle(&b, &copy_linking).await;

    // The source works on: one edit, one new document in a new collection, a rename.
    let revised = json!({ "body": "Annual plans convert best at two months free.\n\nShow prices per month." });
    assert_eq!(a.user("PATCH", &routes::entry(pricing), Some(revised)).await.0, 200);
    a.made(routes::COLLECTIONS, json!({ "name": "Ops", "description": "Operations." })).await;
    let paywall = entry("Paywall placement test", "Paywall after onboarding beats a day-3 paywall.", "Ops");
    let [_] = saved(&a.text("author", "knowledge_save", entries(json!([paywall]))).await);
    let renamed = json!({ "name": "Notes & ideas" });
    assert_eq!(a.user("PATCH", &routes::collection(&text_of(&notes, "id")), Some(renamed)).await.0, 200);
    settle(&a, &linking_a).await;
    let (_, second) = a.export(MAIN).await;

    // An older client is refused as before; one that can show an update gets the preview.
    assert_eq!(b.import(routes::GRAPH_IMPORT, &second, BINARY).await.0, 409);
    let preview = offer(&b, &second).await;
    assert_eq!(preview["graph"]["id"], *copy_id);
    assert_eq!(json!([preview["exact"], preview["older"], preview["nothingToUpdate"]]), json!([true, false, false]));
    let in_file = &preview["fileChanges"];
    assert_eq!(titles(&in_file["added"]), ["Paywall placement test"]);
    assert_eq!(titles(&in_file["updated"]), ["Pricing page teardown"]);
    let update = &in_file["updated"]["items"][0];
    assert_eq!(update["changedIn"], "file");
    assert!(list(&update["fields"]).contains(&json!("body")));
    let changed: Vec<&Value> = list(&update["body"]["parts"]).iter().filter(|part| part["kind"] != "same").collect();
    let removed = json!({ "kind": "removed", "text": "Annual plans should be 20% cheaper than monthly." });
    let added = json!({ "kind": "added", "text": "Annual plans convert best at two months free." });
    assert_eq!(changed, [&removed, &added]);
    assert_eq!(in_file["removed"]["count"], 0);
    assert_eq!(pluck(&in_file["collections"]["added"], "name"), ["Ops"]);
    let [rename] = list(&in_file["collections"]["renamed"]) else { panic!("one rename: {in_file}") };
    assert_eq!(json!([rename["name"], rename["nameHere"], rename["id"]]), json!(["Notes & ideas", "Notes", copy_notes["id"]]));
    let here = &preview["localChanges"];
    assert_eq!(titles(&here["own"]), ["Agency call"]);
    let [edit] = list(&here["edited"]["items"]) else { panic!("one edit: {here}") };
    assert_eq!(json!([edit["id"], edit["changedIn"], edit["titleHere"]]), json!([onboarding, "here", "Onboarding checklist (ours)"]));
    assert_eq!(titles(&here["deleted"]), ["Cold email templates"]);
    assert_eq!(pluck(&here["collections"], "name"), ["Mine"]);
    let (keep_own, mirror) = (&preview["outcomes"]["keep-own"], &preview["outcomes"]["mirror"]);
    assert_eq!(keep_own["entries"], json!({ "before": 3, "after": 5 }));
    assert_eq!(mirror["entries"], json!({ "before": 3, "after": 4 }));
    assert_eq!(keep_own["linking"]["entries"], 1);
    assert_eq!(mirror["linking"], json!({ "entries": 0, "tasks": 0 }));
    assert_eq!(pluck(&mirror["collectionsRemoved"], "name"), ["Mine"]);
    // Nothing has changed yet.
    assert_eq!(titled(&b, copy_id).await, ["Agency call", "Onboarding checklist (ours)", "Pricing page teardown"]);

    // A save in the copy makes the preview stale.
    let apply = async |preview: &Value, mode: &str| {
        let request = json!({ "previewId": preview["previewId"], "mode": mode });
        b.user("POST", &routes::graph_update(copy_id), Some(request)).await
    };
    let late = entry("Late note", "A late note saved while the preview was open.", "Mine");
    let [late] = &saved(&b.text("partner-chat", "knowledge_save", entries(json!([late]))).await);
    let (status, stale) = apply(&preview, "keep-own").await;
    assert_eq!((status, &stale["code"]), (409, &json!("KNOWLEDGE_INVALID")));
    assert_eq!(b.user("DELETE", &in_copy(&routes::entry(late)), None).await.0, 204);
    settle(&b, &copy_linking).await;

    // keep-own.
    let (status, result) = apply(&offer(&b, &second).await, "keep-own").await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(json!([result["graph"]["id"], result["graph"]["name"], result["graph"]["globalChats"]]), json!([copy_id, copy["name"], false]));
    assert_eq!(result["applied"], json!({ "added": 1, "updated": 1, "removed": 0, "linking": 1 }));
    let everything = ["Agency call", "Cold email templates", "Onboarding checklist", "Paywall placement test", "Pricing page teardown"];
    assert_eq!(titled(&b, copy_id).await, everything);
    let collections = b.collections(copy_id).await;
    let after = entries_of(&b, copy_id).await;
    let filed_in = list(&row(&after, pricing)["collections"]).iter().map(|id| text_of(row(&collections, id.as_str().unwrap()), "name"));
    // The source's renamed collection keeps the copy's id, and the partner's own filing stays.
    assert_eq!(sorted(filed_in.collect()), ["Mine", "Notes & ideas"]);
    assert_eq!(sorted(pluck(&collections, "name")), ["Mine", "Notes & ideas", "Ops"]);
    // The profile that selected "Notes" still sees it, renamed; its documents are the source's version.
    assert!(b.text("notes-chat", "knowledge_get", id(pricing)).await.contains("two months free"));
    // Only the partner's own document is linked, as an update of the source's concept graph (the copy's directory is the file's now: every myKG
    // run in it is since the update). The copy reopened with the new directory: its linking is a new one.
    let linking_after = b.linking(copy_id);
    assert!(!Rc::ptr_eq(&linking_after, &copy_linking));
    settle(&b, &linking_after).await;
    let runs = b.mykg_runs(copy_id);
    assert!(!runs.is_empty() && runs.iter().all(|argv| list(argv).contains(&json!("--update"))), "{runs:?}");
    let recent = to_value(&linking_after.snapshot().recent_runs);
    let own_update = |run: &Value| run["mode"] == "update" && run["entries"] == 1 && run["tasks"] == 1;
    assert!(list(&recent).iter().any(own_update), "{recent}");
    assert_eq!(row(&entries_of(&b, copy_id).await, own)["linkState"], "linked");

    // mirror: the next file makes the copy exactly the source.
    let digest = entry("Weekly digest", "Retention: weekly digest emails lift week-4 retention.", "Ops");
    a.text("author", "knowledge_save", entries(json!([digest]))).await;
    settle(&a, &linking_a).await;
    let (_, third) = a.export(MAIN).await;
    let preview = offer(&b, &third).await;
    assert_eq!(titles(&preview["localChanges"]["own"]), ["Agency call"]);
    let (status, mirrored) = apply(&preview, "mirror").await;
    assert_eq!(status, 200, "{mirrored}");
    assert_eq!(mirrored["applied"]["linking"], 0);
    assert_eq!(titled(&b, copy_id).await, titled(&a, MAIN).await);
    let collections = b.collections(copy_id).await;
    assert_eq!(sorted(pluck(&collections, "name")), ["Notes & ideas", "Ops"]);
    row(&collections, &text_of(copy_notes, "id")); // The profile's collection keeps its id.
    settle(&b, &b.linking(copy_id)).await;
    assert!(b.mykg_runs(copy_id).is_empty(), "mirror links nothing");
    // The same file again: nothing to update.
    let same = offer(&b, &third).await;
    assert_eq!(same["nothingToUpdate"], true);
    let cancel = routes::graph_update_preview(copy_id, &text_of(&same, "previewId"));
    assert_eq!(b.user("DELETE", &cancel, None).await.0, 204);
    assert!(b.scratch().await.is_empty(), "no scratch left");
    a.close().await;
    b.close().await;
}
