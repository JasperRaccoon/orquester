//! The wiring over the REAL stores on a temp appdir, with the [`FakeChatHost`] as the daemon's client: what of the trigger-state watcher TS's
//! `catalog-events.test.ts` and `e2e.test.ts` cover through the routes (ported with their harness, downstream).
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::{AgentAccountsResponse, UsageResponse};
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, PullRequestInfo, ReleaseInfo};
use orq_root_3::git::GitService;
use orq_root_3::workflows::git_remote::LsRemoteResult;
use orq_root_6::accounts::LsRemoteOptions;
use orq_workflows_2::workflows::run_store::RunStoreOptions;
use orq_workflows_2::workflows::secrets::WorkflowSecretsServiceOptions;
use orq_workflows_2::workflows::service::{WorkflowEventsInput, WorkflowServiceOptions, publish_workflow_events};
use orq_workflows_2::workflows::state_store::WorkflowStateStoreOptions;
use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{FakeChatHost, FakeChatHostOptions};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use orq_workflows_agent_3::workflows::agent::testing::fake_context::silent_logger;
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use orq_workflows_triggers_1::workflows::triggers::clock::{SystemTriggerClockGuard, mock_system_trigger_clock};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, path};

type RowCheck = Box<dyn Fn(&Value) -> bool>;

/// The bus: every row that went out, and who waits for one.
#[derive(Default)]
struct Bus {
    rows: RefCell<Vec<Value>>,
    other: RefCell<Vec<(String, String)>>,
    waiting: RefCell<Vec<(RowCheck, Deferred<Value>)>>,
}
impl EventPublisher for Bus {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        if (channel, r#type) != ("workflows", "workflow.upserted") {
            self.other.borrow_mut().push((channel.into(), r#type.into()));
            return;
        }
        let row = payload["workflow"].clone();
        self.rows.borrow_mut().push(row.clone());
        self.waiting.borrow_mut().retain(|(matches, found)| !(matches(&row) && found.resolve(row.clone())));
    }
}
impl Bus {
    /// The next row that `matches`, from the call on.
    fn next(&self, matches: impl Fn(&Value) -> bool + 'static) -> rt::Promise<Value> {
        let found = Deferred::new();
        self.waiting.borrow_mut().push((Box::new(matches), found.clone()));
        found.promise()
    }
}

struct Nobody;
impl UsageReader for Nobody {
    fn snapshot(&self) -> UsageResponse {
        UsageResponse::default()
    }
}
impl AccountsReader for Nobody {
    fn list(&self) -> AgentAccountsResponse {
        AgentAccountsResponse::default()
    }
}
/// A remote that cannot be read.
#[async_trait(?Send)]
impl GitRemoteReader for Nobody {
    async fn ls_remote(&self, _: Option<&str>, _: &str, _: LsRemoteOptions) -> Result<LsRemoteResult> {
        Err(Error::new("the remote is away"))
    }
    async fn list_pull_requests(&self, _: Option<&str>, _: &str, _: &ConditionalListOptions) -> Result<ConditionalPage<PullRequestInfo>> {
        Err(Error::new("the remote is away"))
    }
    async fn list_releases(&self, _: Option<&str>, _: &str, _: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        Err(Error::new("the remote is away"))
    }
}

struct Booted {
    wf: Rc<WorkflowDaemon>,
    service: Rc<WorkflowService>,
    state: Rc<WorkflowStateStore>,
    bus: Rc<Bus>,
    host: Rc<FakeChatHost>,
    clock: Rc<ManualClock>,
    _mocked: SystemTriggerClockGuard,
    root: TempDir,
}
impl Booted {
    async fn create(&self, nodes: Value, edges: Value) -> String {
        let project = json!({ "kind": "existing", "projectPath": path::join(&[self.root.path(), "acme", "app"]) });
        let request = json!({
            "name": "Nightly", "enabled": true, "settings": { "timezone": "UTC" }, "project": project, "nodes": nodes, "edges": edges
        });
        self.service.create(&request).await.unwrap().workflow.id.clone()
    }
    async fn close(&self) {
        self.wf.stop().await.unwrap();
        self.service.flush().await;
        self.state.flush().await;
    }
}

async fn boot() -> Booted {
    let root = temp_dir("workflow-wiring-");
    let at = |name: &str| path::join(&[root.path(), name]);
    let clock = ManualClock::starting_at("2026-09-29T12:00:00.000Z");
    let mocked = mock_system_trigger_clock(clock.clone());
    let catalog: Rc<RefCell<Option<Rc<dyn ValidationCatalog>>>> = Rc::default();
    let bound = catalog.clone();
    let service = WorkflowService::new(WorkflowServiceOptions {
        file: at("workflows.json"),
        logger: None,
        secret_names: None,
        saved_prompt_ids: None,
        session_profile_ids: None,
        // Late-bound as in the daemon: the workflow daemon below owns the catalogue.
        agent_catalog: Some(Rc::new(move || bound.borrow().clone()?.current())),
    });
    service.load().await.unwrap();
    let secrets = WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: at("workflow-secrets.json"), logger: None });
    let run_store = FileRunStore::new(RunStoreOptions { dir: at("workflow-runs"), logger: None });
    run_store.init().await;
    let state = WorkflowStateStore::new(WorkflowStateStoreOptions { path: at("workflow-state.json"), logger: None });
    let bus = Rc::new(Bus::default());
    let (workspaces, fs_root) = (root.path().to_owned(), root.path().to_owned());
    let wf = create_workflow_daemon(WorkflowDaemonDeps {
        service: service.clone(),
        secrets: secrets.clone(),
        run_store,
        state: state.clone(),
        broadcaster: bus.clone(),
        usage: Rc::new(Nobody),
        accounts: Rc::new(Nobody),
        git: GitService::new(),
        git_remote: Rc::new(Nobody),
        read_workspace_meta: Rc::new(|_| Box::pin(async { Ok(None) })),
        saved_prompts: Rc::new(|_| None),
        workspaces_dir: Rc::new(move || workspaces.clone()),
        fs_root: Rc::new(move || fs_root.clone()),
        appdir_tmp: Some(at("tmp")),
        box_sandbox: None,
        push: None,
        logger: silent_logger(),
    });
    catalog.replace(Some(wf.validation_catalog.clone()));
    let rows = wf.clone();
    publish_workflow_events(WorkflowEventsInput {
        service: &service,
        secrets: Some(&secrets),
        broadcaster: wf.events.clone(),
        summarize: Rc::new(move |workflow| Ok(rows.summarize(workflow))),
    });
    let host = FakeChatHost::new(FakeChatHostOptions::new(FakeClock::starting_at("2026-09-29T12:00:00.000Z")));
    wf.start(host.clone()).await.unwrap();
    Booted { wf, service, state, bus, host, clock, _mocked: mocked, root }
}

/// The next run computed after an edit's own event goes out once; a poll that starts to fail goes out on the watcher's next look; a stopped
/// daemon arms nothing.
#[rt::test]
async fn moved_trigger_state_goes_out_once() {
    let h = boot().await;
    let schedule = json!({ "preset": { "kind": "cron" }, "cron": "0 * * * *" });
    let push = json!({ "repo": { "kind": "url", "url": "https://github.com/acme/app.git" }, "event": { "kind": "push", "branches": ["main"] } });
    let nodes = json!([
        { "id": "s", "type": "trigger.schedule", "name": "Hourly", "config": schedule },
        { "id": "g", "type": "trigger.git", "name": "Push", "config": push },
        { "id": "c", "type": "code", "name": "Run" }
    ]);
    let next_run = "2026-09-29T13:00:00.000Z";
    let settled = h.bus.next(move |row| row["triggers"][0]["nextRunAt"] == next_run);
    let id = h.create(nodes, json!([{ "source": "s", "target": "c" }, { "source": "g", "target": "c" }])).await;
    settled.await;
    assert_eq!(h.wf.shared.trigger_state(&id, "s"), Some(TriggerState { next_run_at: Some(Some(next_run.into())), ..TriggerState::default() }));
    assert_eq!(h.wf.shared.trigger_state(&id, "c"), None);
    h.wf.poller.idle().await;

    // The watcher's look at 15 s finds the first poll (within 10 s) failed.
    let sent = h.bus.rows.borrow().len();
    h.clock.advance_sync(12_000);
    h.wf.poller.idle().await;
    assert_eq!(h.bus.rows.borrow().len(), sent, "nothing goes out before the watcher looks");
    h.clock.advance_sync(3_000);
    let rows = h.bus.rows.borrow().clone();
    assert_eq!(rows.len(), sent + 1);
    let git = h.wf.shared.trigger_state(&id, "g").unwrap();
    assert!(git.next_run_at.is_none() && git.last_error.clone().flatten().is_some());
    assert_eq!(rows[sent]["triggers"][1]["lastError"], json!(git.last_error.flatten()));
    // Unmoved, it is not said again.
    h.clock.advance_sync(TRIGGER_STATE_CHECK_MS);
    assert_eq!(h.bus.rows.borrow().len(), sent + 1);

    // Other channels pass through as they are.
    h.wf.events.publish("registry", "registry.changed", json!({}));
    assert!(h.bus.other.borrow().contains(&("registry".into(), "registry.changed".into())));

    h.close().await;
    assert_eq!(h.clock.pending(), Vec::<i64>::new());
    h.wf.start(h.host.clone()).await.unwrap();
    assert_eq!(h.clock.pending(), Vec::<i64>::new());
}

/// Debug lines are dropped; the others carry their meta as JSON.
#[test]
fn log_lines() {
    assert_eq!(log_line("started", &Value::Null), "[workflows] started");
    assert_eq!(log_line("failed", &json!({ "runId": "r", "n": 1 })), "[workflows] failed {\"runId\":\"r\",\"n\":1}");
}
