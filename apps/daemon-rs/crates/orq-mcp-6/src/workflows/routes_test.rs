//! Port of apps/daemon/src/workflows/routes.test.ts
//!
//! Here, above `orq-workflows-2`'s routes, because `report_step_result`'s tests act through the principal tokens.
use crate::mcp::principal::{mint_principal_token, register_principal_hook};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{
    AccountSelectionDecision, DecideWorkflowGateRequest, DecideWorkflowGateResponse, ListWorkflowGatesQuery, ListWorkflowGatesResponse,
    ListWorkflowRunsResponse, ReportWorkflowStepResponse, RunWorkflowRequest, RunWorkflowResponse, StepReportArgs, Workflow, WorkflowErrorCode,
    WorkflowInputError, WorkflowProblem, WorkflowRun, WorkflowStepReport, WorkflowSummary, workflow_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, PRINCIPAL_TOKEN_HEADER};
use orq_config_3::config_pkg::AgentChainEntry;
use orq_workflows_1::workflows::contracts::{
    CreateTempProject, FinishedRun, ListRunsOptions, LogStream, NodeOutput, PersistedRun, ProjectContext, ProjectOps, RunCaller, WorkflowEngine,
};
use orq_workflows_2::workflows::routes::{ProjectPathTarget, WorkflowRouteDeps, register_workflow_routes};
use orq_workflows_2::workflows::run_context::WorkflowEngineError;
use orq_workflows_2::workflows::run_store::{FileRunStore, RunStoreOptions};
use orq_workflows_2::workflows::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use orq_workflows_2::workflows::service::{WorkflowService, WorkflowServiceOptions};
use orq_workflows_2::workflows::summary::{WorkflowSummaryDeps, build_workflow_summary};
use rt::console::silent;
use rt::http::RequestOptions;
use rt::json::with;
use rt::testing::{TempDir, hold_file_calls, temp_dir};
use rt::uri::encode_uri_component;
use rt::url::Url;
use rt::{Deferred, Error, Result, fs, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Harness {
    app: Fastify,
    service: Rc<WorkflowService>,
    secrets: Rc<WorkflowSecretsService>,
    run_store: Rc<FileRunStore>,
    engine: Rc<RefCell<Option<Rc<dyn WorkflowEngine>>>>,
    dir: TempDir,
}

#[derive(Default)]
struct HarnessOptions {
    projects: Option<Rc<dyn ProjectOps>>,
    principals: bool,
}

async fn harness_with(options: HarnessOptions) -> Harness {
    let dir = temp_dir("orq-wf-routes-");
    let secrets = WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: dir.join("workflow-secrets.json"), logger: Some(silent()) });
    secrets.load().await;
    let named = secrets.clone();
    let service = WorkflowService::new(WorkflowServiceOptions {
        file: dir.join("workflows.json"),
        logger: Some(silent()),
        secret_names: Some(Rc::new(move |id| named.names(id))),
        saved_prompt_ids: Some(Rc::new(|| vec!["prompt-1".into()])),
        session_profile_ids: None,
        agent_catalog: None,
    });
    service.load().await.unwrap();
    let run_store = FileRunStore::new(RunStoreOptions { dir: dir.join("workflow-runs"), logger: Some(silent()) });
    run_store.init().await;
    let engine: Rc<RefCell<Option<Rc<dyn WorkflowEngine>>>> = Rc::default();
    let app = Fastify::new(FastifyOptions::default());
    if options.principals {
        register_principal_hook(&app);
    }
    let current = engine.clone();
    let deps = WorkflowRouteDeps {
        service: service.clone(),
        secrets: secrets.clone(),
        run_store: run_store.clone(),
        engine: Rc::new(move || current.borrow().clone()),
        saved_prompt_ids: Rc::new(|| vec!["prompt-1".into()]),
        project_path_filter: Rc::new(|path| Some(ProjectPathTarget { path: path.into(), workspace: path.split('/').nth(2)?.into() })),
        projects: options.projects,
        agent_catalog_ready: None,
    };
    register_workflow_routes(&app, deps);
    app.ready().await.unwrap();
    Harness { app, service, secrets, run_store, engine, dir }
}
async fn harness() -> Harness {
    harness_with(HarnessOptions::default()).await
}

fn create_body(over: Value) -> Value {
    let base = json!({
        "name": "Nightly",
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": [{ "id": "t", "type": "trigger.manual", "name": "Start" }, { "id": "c", "type": "code", "name": "Run" }],
        "edges": [{ "source": "t", "target": "c" }]
    });
    with(base, over)
}
fn persisted_run(workflow: &Workflow, id: &str, over: Value) -> PersistedRun {
    let base = json!({
        "version": 1,
        "id": id,
        "workflowId": workflow.id,
        "workflowName": workflow.name,
        "status": "succeeded",
        "trigger": { "kind": "manual" },
        "test": false,
        "queuedAt": "2026-09-28T10:00:00.000Z",
        "definition": json::to_value(workflow),
        "triggerPayload": { "kind": "manual", "input": null },
        "blocks": {},
        "takenEdges": [],
        "deadEdges": [],
        "depth": 0
    });
    json::from_value(with(base, over)).unwrap()
}
/// A succeeded first attempt.
fn block(node_id: &str, name: &str, r#type: &str, output: Value) -> Value {
    json!({ "nodeId": node_id, "name": name, "type": r#type, "status": "succeeded", "attempt": 1, "output": output })
}

fn body_of(response: &InjectResponse) -> Value {
    response.json().unwrap_or_else(|error| panic!("{error}: {}", response.body()))
}
/// `response.json().error.code`.
fn code_of(response: &InjectResponse) -> String {
    body_of(response)["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {}", response.body())).to_owned()
}
#[track_caller]
fn refused(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!((response.status_code, code_of(response).as_str()), (status, code), "{}", response.body());
}
/// One field of each of an array's items, as text.
fn texts(items: &Value, field: &str) -> Vec<String> {
    items.as_array().unwrap().iter().map(|item| item[field].as_str().unwrap_or_else(|| panic!("no {field}: {item}")).to_owned()).collect()
}
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}
fn keys(value: &Value) -> Vec<String> {
    sorted(value.as_object().unwrap().keys().cloned().collect())
}

impl Harness {
    async fn inject(&self, options: impl Into<Inject>) -> InjectResponse {
        self.app.inject(options).await.unwrap()
    }
    async fn get(&self, url: impl Into<String>) -> InjectResponse {
        self.inject(Inject::get(url)).await
    }
    async fn post(&self, url: impl Into<String>, payload: Value) -> InjectResponse {
        self.inject(Inject::post(url).payload(payload)).await
    }
    async fn create_workflow(&self, over: Value) -> Workflow {
        let response = self.post(workflow_routes::CREATE, create_body(over)).await;
        assert_eq!(response.status_code, 201, "{}", response.body());
        json::from_value(body_of(&response)["workflow"].clone()).unwrap()
    }
    async fn record(&self, run: PersistedRun) {
        self.run_store.create(&run).await.unwrap();
    }
    fn set_engine(&self) -> Rc<FakeEngine> {
        let engine = Rc::new(FakeEngine {
            run_store: self.run_store.clone(),
            calls: RefCell::default(),
            live: Cell::new(false),
            log_path: RefCell::default(),
            cancel_result: Cell::new(true),
            run_error: RefCell::default(),
            test_error: RefCell::default(),
        });
        self.engine.replace(Some(engine.clone()));
        engine
    }
    /// Nothing listens, and nothing writes into the directory as it goes.
    async fn close(self) {
        self.app.close().await.unwrap();
        self.secrets.flush().await;
        self.service.flush().await;
        self.run_store.flush().await;
    }
}

struct FakeEngine {
    run_store: Rc<FileRunStore>,
    calls: RefCell<Vec<String>>,
    live: Cell<bool>,
    log_path: RefCell<Option<String>>,
    cancel_result: Cell<bool>,
    run_error: RefCell<Option<Error>>,
    test_error: RefCell<Option<Error>>,
}
fn started(run_id: &str, error: &RefCell<Option<Error>>) -> Result<RunWorkflowResponse> {
    match error.borrow().clone() {
        Some(error) => Err(error),
        None => Ok(RunWorkflowResponse { run_id: Some(run_id.into()), ..Default::default() }),
    }
}
#[async_trait(?Send)]
impl WorkflowEngine for FakeEngine {
    async fn run(&self, _workflow_id: &str, _request: RunWorkflowRequest, _caller: RunCaller) -> Result<RunWorkflowResponse> {
        started("run-new", &self.run_error)
    }
    async fn decide_gate(&self, _: &str, _: &str, _: DecideWorkflowGateRequest, _: &CallerPrincipal) -> Result<DecideWorkflowGateResponse> {
        Err(Error::type_error("engine.decideGate is not a function"))
    }
    async fn list_gates(&self, _query: ListWorkflowGatesQuery) -> Result<ListWorkflowGatesResponse> {
        Err(Error::type_error("engine.listGates is not a function"))
    }
    async fn test_node(&self, _workflow_id: &str, _node_id: &str) -> Result<RunWorkflowResponse> {
        started("run-test", &self.test_error)
    }
    async fn cancel(&self, run_id: &str) -> Result<bool> {
        self.calls.borrow_mut().push(format!("cancel:{run_id}"));
        Ok(self.cancel_result.get())
    }
    async fn wait_for_run(&self, _run_id: &str) -> Result<FinishedRun> {
        Err(Error::type_error("engine.waitForRun is not a function"))
    }
    async fn get_run(&self, _run_id: &str) -> Result<Option<WorkflowRun>> {
        Ok(None)
    }
    async fn list_runs(&self, workflow_id: &str, opts: ListRunsOptions) -> Result<ListWorkflowRunsResponse> {
        self.run_store.list_for_workflow(workflow_id, opts).await
    }
    async fn node_output(&self, _run_id: &str, node_id: &str) -> Result<NodeOutput> {
        Ok(if node_id == "c" { NodeOutput { found: true, output: Some(json!({ "from": "engine" })) } } else { NodeOutput::default() })
    }
    async fn node_log_path(&self, _run_id: &str, _node_id: &str, _stream: LogStream) -> Result<Option<String>> {
        Ok(self.log_path.borrow().clone())
    }
    fn is_node_log_live(&self, _run_id: &str, _node_id: &str) -> bool {
        self.live.get()
    }
    async fn delete_temp_project(&self, _run_id: &str) -> Result<bool> {
        Ok(true)
    }
    async fn report_step_result(&self, session_id: &str, report: StepReportArgs) -> Result<ReportWorkflowStepResponse> {
        self.calls.borrow_mut().push(format!("report:{session_id}"));
        let text = |value: Option<Value>| value.and_then(|value| value.as_str().map(str::to_owned));
        Ok(ReportWorkflowStepResponse {
            recorded: true,
            run_id: "run-1".into(),
            workflow_id: "wf".into(),
            node_id: "n".into(),
            node_name: "Review".into(),
            replaced: false,
            report: WorkflowStepReport {
                outcome: text(report.outcome),
                summary: text(report.summary).unwrap_or_default(),
                outputs: None,
                session_id: session_id.into(),
                reported_at: "2026-11-10T00:00:00.000Z".into(),
                origin: rt::Origin::new(),
            },
        })
    }
    async fn account_preview(&self, _chain: Vec<AgentChainEntry>, _project_path: Option<&str>) -> Result<AccountSelectionDecision> {
        Ok(AccountSelectionDecision { reason: "none".into(), ..Default::default() })
    }
    fn summarize(&self, workflow: &Rc<Workflow>) -> Result<WorkflowSummary> {
        Ok(build_workflow_summary(workflow, &WorkflowSummaryDeps::new(self.run_store.clone())))
    }
    async fn resume(&self) -> Result<()> {
        Ok(())
    }
    fn start(&self) {}
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
}

/// without the engine: acting routes answer 503 ENGINE_UNAVAILABLE
#[rt::test]
async fn without_the_engine_acting_routes_answer_503() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    h.record(persisted_run(&workflow, "run-1", json!({ "status": "running" }))).await;
    let cases = [
        (workflow_routes::run(&workflow.id), Some(json!({}))),
        (workflow_routes::test_node(&workflow.id, "c"), None),
        (workflow_routes::run_cancel("run-1"), None),
        (workflow_routes::run_delete_temp_project("run-1"), None),
        (workflow_routes::ACCOUNT_PREVIEW.to_owned(), Some(json!({ "chain": [] }))),
    ];
    for (url, payload) in cases {
        let request = Inject::post(url);
        let response = h.inject(match payload {
            Some(payload) => request.payload(payload),
            None => request,
        });
        refused(&response.await, 503, "ENGINE_UNAVAILABLE");
    }
    h.close().await;
}

/// without the engine: history, run detail and outputs are read from the run store
#[rt::test]
async fn without_the_engine_runs_are_read_from_the_store() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    let whole = json!({ "text": "w".repeat(80 * 1024) });
    let output_file = h.run_store.write_output_file("run-1", "c", 1, &whole).await.unwrap();
    let blocks = json!({
        "c": with(block("c", "Run", "code", json!({ "preview": true })), json!({ "outputFile": output_file })),
        "t": block("t", "Start", "trigger.manual", json!({ "kind": "manual", "input": 1 }))
    });
    h.record(persisted_run(&workflow, "run-1", json!({ "blocks": blocks }))).await;
    h.record(persisted_run(&workflow, "run-2", json!({ "queuedAt": "2026-09-28T11:00:00.000Z" }))).await;

    let list = h.get(format!("{}?limit=1", workflow_routes::runs(&workflow.id))).await;
    assert_eq!(list.status_code, 200);
    let list = body_of(&list);
    assert_eq!(texts(&list["runs"], "id"), ["run-2"]);
    assert_eq!(list["before"], "run-2");
    let next = h.get(format!("{}?limit=1&before=run-2", workflow_routes::runs(&workflow.id))).await;
    assert_eq!(texts(&body_of(&next)["runs"], "id"), ["run-1"]);

    let detail = h.get(workflow_routes::run_detail("run-1")).await;
    assert_eq!(detail.status_code, 200);
    let run = &body_of(&detail)["run"];
    assert_eq!(run["blocks"]["c"]["outputTruncated"], true);
    assert!(run["blocks"]["c"].get("outputFile").is_none());
    assert!(run.get("version").is_none());

    assert_eq!(body_of(&h.get(workflow_routes::node_output("run-1", "c")).await), json!({ "output": whole }));
    let trigger = h.get(workflow_routes::node_output("run-1", "t")).await;
    assert_eq!(body_of(&trigger), json!({ "output": { "kind": "manual", "input": 1 } }));
    assert_eq!(code_of(&h.get(workflow_routes::node_output("run-1", "zz")).await), "NODE_NOT_FOUND");
    assert_eq!(code_of(&h.get(workflow_routes::run_detail("nope")).await), "RUN_NOT_FOUND");
    assert_eq!(h.get(workflow_routes::runs("nope")).await.status_code, 404);
    h.close().await;
}

/// Not in the TS suite: a run another version froze is served as it stands, in the list and in full.
#[rt::test]
async fn a_run_of_another_version_is_served_as_it_stands() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    let mut definition = json::to_value(&workflow);
    definition["nodes"][1] = json!({ "id": "c", "name": "Run", "type": "telepathy", "config": { "wave": 1 }, "aura": "blue" });
    definition["project"] = json!({ "kind": "cloud", "region": "eu" });
    definition["edges"][0]["loop"] = json!({ "until": "dawn" });
    let blocks = json!({ "c": block("c", "Run", "telepathy", json!(1)) });
    h.record(persisted_run(&workflow, "run-1", json!({ "definition": definition, "blocks": blocks }))).await;

    let list = body_of(&h.get(workflow_routes::runs(&workflow.id)).await);
    assert_eq!(texts(&list["runs"], "id"), ["run-1"]);
    let detail = h.get(workflow_routes::run_detail("run-1")).await;
    assert_eq!(detail.status_code, 200);
    let run = &body_of(&detail)["run"];
    assert_eq!((&run["definition"], &run["blocks"]), (&definition, &blocks));
    assert!(run.get("version").is_none());
    assert_eq!(body_of(&h.get(workflow_routes::node_output("run-1", "c")).await), json!({ "output": 1 }));
    h.close().await;
}

/// validate uses the daemon's saved-prompt catalog and reports malformed or missing resources
#[rt::test]
async fn validate_uses_the_saved_prompt_catalog() {
    let h = harness().await;
    let mut candidate = json::to_value(&h.create_workflow(json!({})).await);
    candidate["nodes"].as_array_mut().unwrap().push(json!({
        "id": "a",
        "type": "agent",
        "name": "Agent",
        "position": { "x": 0, "y": 0 },
        "config": { "prompt": { "kind": "saved", "promptId": "missing" }, "chain": [{ "agent": "claude", "model": "opus" }] }
    }));
    let validate = h.post(workflow_routes::VALIDATE, json!({ "workflow": candidate })).await;
    assert_eq!(validate.status_code, 200);
    assert!(texts(&body_of(&validate)["problems"], "code").iter().any(|code| code == "unknown_saved_prompt"));
    assert_eq!(h.post(workflow_routes::VALIDATE, json!({})).await.status_code, 400);

    assert_eq!(code_of(&h.get(workflow_routes::workflow("nope")).await), "WORKFLOW_NOT_FOUND");
    h.close().await;
}

/// the list filters by project: the existing project, plus temp workflows of its workspace
#[rt::test]
async fn the_list_filters_by_project() {
    let h = harness().await;
    let temp_in = |workspace: &str| json!({ "kind": "temp", "workspace": workspace, "source": { "kind": "empty" } });
    let mine = h.create_workflow(json!({ "name": "Mine", "settings": { "notify": { "onFailure": false, "onSuccess": true } } })).await;
    let temp = h.create_workflow(json!({ "name": "Temp", "project": temp_in("ws") })).await;
    h.create_workflow(json!({ "name": "Other", "project": { "kind": "existing", "projectPath": "/w/ws/other" } })).await;
    h.create_workflow(json!({ "name": "Elsewhere", "project": temp_in("ws2") })).await;

    let all = h.get(workflow_routes::LIST).await;
    assert_eq!(body_of(&all)["workflows"].as_array().unwrap().len(), 4);
    let filtered = h.get(format!("{}?projectPath={}", workflow_routes::LIST, encode_uri_component("/w/ws/app"))).await;
    let filtered = &body_of(&filtered)["workflows"];
    assert_eq!(sorted(texts(filtered, "id")), sorted(vec![mine.id.clone(), temp.id.clone()]));
    let row = |id: &str| filtered.as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
    assert_eq!((&row(&mine.id)["nodeCount"], &row(&mine.id)["errorCount"]), (&json!(2), &json!(0)));
    assert_eq!(row(&mine.id)["notify"], json!({ "onFailure": false, "onSuccess": true }));
    assert_eq!(row(&temp.id)["notify"], json!({ "onFailure": true, "onSuccess": false }));
    h.close().await;
}

/// the schedule preview
#[rt::test]
async fn the_schedule_preview() {
    let h = harness().await;
    let preview = async |query: String| body_of(&h.get(format!("{}?cron={query}", workflow_routes::SCHEDULE_PREVIEW)).await);
    let quarterly = preview(format!("{}&tz=UTC&count=3", encode_uri_component("*/15 * * * *"))).await;
    assert_eq!(quarterly["valid"], true);
    assert_eq!(quarterly["next"].as_array().unwrap().len(), 3);
    let capped = preview(format!("{}&count=500", encode_uri_component("0 * * * *"))).await;
    assert_eq!(capped["next"].as_array().unwrap().len(), 20);
    let invalid = preview("nope".into()).await;
    assert_eq!(invalid["valid"], false);
    assert!(invalid["error"].is_string());
    assert_eq!(invalid["next"], json!([]));
    h.close().await;
}

fn put(url: impl Into<String>, payload: Value) -> Inject {
    Inject::put(url).payload(payload)
}

/// secrets: names only, write-only values, scoped to an existing workflow
#[rt::test]
async fn secrets_are_names_only_and_scoped() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    let global = h.inject(put(workflow_routes::secret("API_KEY"), json!({ "value": "sekret-value" }))).await;
    assert_eq!(global.status_code, 200);
    assert_eq!(texts(&body_of(&global)["secrets"], "name"), ["API_KEY"]);
    let own = format!("{}?workflowId={}", workflow_routes::secret("API_KEY"), workflow.id);
    assert_eq!(h.inject(put(own, json!({ "value": "own-value" }))).await.status_code, 200);
    let list = h.get(format!("{}?workflowId={}", workflow_routes::SECRETS, workflow.id)).await;
    assert_eq!(texts(&body_of(&list)["secrets"], "scope"), ["global", "workflow"]);
    assert!(!list.body().contains("sekret") && !list.body().contains("own-value"));

    let foreign = format!("{}?workflowId=nope", workflow_routes::secret("X_Y"));
    assert_eq!(h.inject(put(foreign, json!({ "value": "v" }))).await.status_code, 404);
    refused(&h.inject(put(workflow_routes::secret("bad-name"), json!({ "value": "v" }))).await, 400, "SECRET_INVALID");
    assert_eq!(code_of(&h.inject(put(workflow_routes::secret("NO_VALUE"), json!({}))).await), "SECRET_INVALID");
    assert_eq!(h.inject(Inject::delete(workflow_routes::secret("API_KEY"))).await.status_code, 204);
    assert_eq!(json::to_value(&h.secrets.resolve(&workflow.id)), json!({ "API_KEY": "own-value" }));
    h.close().await;
}

/// delete cascades: active runs cancelled through the engine, runs and secrets removed
#[rt::test]
async fn delete_cascades_to_runs_and_secrets() {
    let h = harness().await;
    let engine = h.set_engine();
    let workflow = h.create_workflow(json!({})).await;
    let keep = h.create_workflow(json!({ "name": "Keep" })).await;
    h.record(persisted_run(&workflow, "run-active", json!({ "status": "running" }))).await;
    h.record(persisted_run(&workflow, "run-done", json!({}))).await;
    h.record(persisted_run(&keep, "run-keep", json!({}))).await;
    h.secrets.set("OWN", "value-1", Some(&workflow.id)).await.unwrap();
    h.secrets.set("GLOBAL", "value-2", None).await.unwrap();

    let stale = h.inject(Inject::delete(format!("{}?revision=7", workflow_routes::workflow(&workflow.id)))).await;
    assert_eq!(stale.status_code, 409);
    let response = h.inject(Inject::delete(workflow_routes::workflow(&workflow.id))).await;
    assert_eq!(response.status_code, 204);
    assert_eq!(*engine.calls.borrow(), ["cancel:run-active"]);
    assert!(h.service.get(&workflow.id).is_none());
    let mut runs = fs::readdir(&h.dir.join("workflow-runs")).await.unwrap();
    runs.retain(|name| name.starts_with("run-"));
    assert_eq!(runs, ["run-keep"]);
    assert_eq!(json::to_value(&h.secrets.resolve(&workflow.id)), json!({ "GLOBAL": "value-2" }));
    // Listing the deleted workflow's secrets is a 404, never the global list.
    let listed = h.get(format!("{}?workflowId={}", workflow_routes::SECRETS, workflow.id)).await;
    refused(&listed, 404, "WORKFLOW_NOT_FOUND");
    assert!(!listed.body().contains("GLOBAL"));
    assert_eq!(code_of(&h.get(format!("{}?workflowId=never-was", workflow_routes::SECRETS)).await), "WORKFLOW_NOT_FOUND");
    assert_eq!(h.get(workflow_routes::SECRETS).await.status_code, 200, "no workflowId: the global list");
    h.close().await;
}

/// with the engine: runs, tests, cancels and summaries go through it
#[rt::test]
async fn with_the_engine_runs_tests_and_cancels_go_through_it() {
    let h = harness().await;
    let engine = h.set_engine();
    let workflow = h.create_workflow(json!({})).await;
    h.record(persisted_run(&workflow, "run-1", json!({ "status": "running" }))).await;

    assert_eq!(h.post(workflow_routes::run("nope"), json!({})).await.status_code, 404);
    assert_eq!(code_of(&h.inject(Inject::post(workflow_routes::test_node(&workflow.id, "zz"))).await), "NODE_NOT_FOUND");
    engine.cancel_result.set(false);
    refused(&h.inject(Inject::post(workflow_routes::run_cancel("run-1"))).await, 409, "RUN_NOT_ACTIVE");
    assert_eq!(h.inject(Inject::post(workflow_routes::run_cancel("nope"))).await.status_code, 404);
    h.close().await;
}

/// log windows are redacted and report their position
#[rt::test]
async fn log_windows_are_redacted_and_report_their_position() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    h.secrets.set("KEY", "hunter22", Some(&workflow.id)).await.unwrap();
    let blocks = json!({ "c": { "nodeId": "c", "name": "Run", "type": "code", "status": "succeeded", "attempt": 1 } });
    h.record(persisted_run(&workflow, "run-1", json!({ "blocks": blocks }))).await;
    let attempt = h.run_store.attempt_dir("run-1", "c", 1).await.unwrap();
    let text = "token hunter22 done\n";
    fs::write_file(&rt::path::join(&[&attempt, "stdout.log"]), text).await.unwrap();
    let log = async |run_id: &str, stream: &str| h.get(format!("{}?stream={stream}", workflow_routes::node_log(run_id, "c"))).await;
    let window = log("run-1", "stdout").await;
    assert_eq!(window.status_code, 200);
    assert_eq!(window.body(), "token «secret:KEY» done\n");
    assert_eq!(window.header("x-log-eof"), Some("1"));
    assert_eq!(window.header("x-log-next-offset"), Some(text.len().to_string().as_str()));
    assert_eq!(window.header("x-log-live"), Some("0"));
    let json = h.get(format!("{}?maxBytes=8&format=json", workflow_routes::node_log("run-1", "c"))).await;
    let served = json!({ "text": "token «secret:KEY»", "nextOffset": "token hunter22".len(), "eof": false, "size": text.len() });
    assert_eq!(json::parse(json.body()).unwrap(), served);
    assert_eq!(log("run-1", "stderr").await.body(), "");
    assert_eq!(log("run-1", "both").await.status_code, 400);
    assert_eq!(h.get(workflow_routes::node_log("nope", "c")).await.status_code, 404);
    h.close().await;
}

/// a sub-workflow's log is redacted with the secrets of the runs above it too
#[rt::test]
async fn a_sub_workflows_log_is_redacted_with_the_secrets_of_the_runs_above_it_too() {
    let h = harness().await;
    let passes = json!({ "workflowId": "child", "input": "{{ secrets.KEY | upper }}" });
    let filtering = json!({ "nodes": [
        { "id": "t", "type": "trigger.manual", "name": "Start" }, { "id": "c", "type": "workflow", "name": "Run", "config": passes }
    ] });
    let (parent, child) = (h.create_workflow(filtering).await, h.create_workflow(json!({ "name": "Child" })).await);
    h.secrets.set("KEY", "hunter22", Some(&parent.id)).await.unwrap();
    h.secrets.set("KEY", "swordfish", Some(&child.id)).await.unwrap();
    h.record(persisted_run(&parent, "run-1", json!({ "secretExpressions": ["secrets.KEY | json"] }))).await;
    let blocks = json!({ "c": { "nodeId": "c", "name": "Run", "type": "code", "status": "succeeded", "attempt": 1 } });
    h.record(persisted_run(&child, "run-2", json!({ "parentRunId": "run-1", "depth": 1, "blocks": blocks }))).await;
    let attempt = h.run_store.attempt_dir("run-2", "c", 1).await.unwrap();
    fs::write_file(&rt::path::join(&[&attempt, "stdout.log"]), "given hunter22 as HUNTER22 and \"hunter22\", own swordfish\n").await.unwrap();
    // A run the index does not list is read from its folder.
    let unlisted = h.run_store.attempt_dir("run-3", "c", 1).await.unwrap();
    let run_file = |attempt: &str, id: &str| rt::path::join(&[attempt.split(id).next().unwrap(), id, "run.json"]);
    let run = fs::read_file_to_string(&run_file(&attempt, "run-2")).await.unwrap().replace("run-2", "run-3");
    fs::write_file(&run_file(&unlisted, "run-3"), run).await.unwrap();
    fs::write_file(&rt::path::join(&[&unlisted, "stdout.log"]), "given hunter22 as HUNTER22 and \"hunter22\", own swordfish\n").await.unwrap();
    for id in ["run-2", "run-3"] {
        let shown = "given «secret:KEY (parent)» as «secret:KEY | upper» and «secret:KEY | json», own «secret:KEY»\n";
        assert_eq!(h.get(workflow_routes::node_log(id, "c")).await.body(), shown, "{id}");
    }
    h.close().await;
}

/// the log of a run whose stored definition is damaged is still redacted with its raw secrets
#[rt::test]
async fn the_log_of_a_run_whose_stored_definition_is_damaged() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    h.secrets.set("KEY", "hunter22", Some(&workflow.id)).await.unwrap();
    let mut unread = json::to_value(&workflow);
    unread["nodes"] = json!([{ "id": "s", "type": "switch", "name": "Route" }]);
    for (id, definition) in [("run-1", json!({})), ("run-2", unread)] {
        let blocks = json!({ "c": { "nodeId": "c", "name": "Run", "type": "code", "status": "succeeded", "attempt": 1 } });
        h.record(persisted_run(&workflow, id, json!({ "definition": definition, "blocks": blocks }))).await;
        let attempt = h.run_store.attempt_dir(id, "c", 1).await.unwrap();
        fs::write_file(&rt::path::join(&[&attempt, "stdout.log"]), "token hunter22\n").await.unwrap();
        assert_eq!(h.get(workflow_routes::node_log(id, "c")).await.body(), "token «secret:KEY»\n", "{id}");
    }
    h.close().await;
}

/// a sub-workflow's log is refused once a run above it, or that run's workflow, is gone
#[rt::test]
async fn a_sub_workflows_log_is_refused_once_a_run_above_it_is_gone() {
    let h = harness().await;
    let (parent, child) = (h.create_workflow(json!({})).await, h.create_workflow(json!({ "name": "Child" })).await);
    h.secrets.set("KEY", "hunter22", Some(&parent.id)).await.unwrap();
    h.record(persisted_run(&parent, "run-1", json!({}))).await;
    let blocks = json!({ "c": { "nodeId": "c", "name": "Run", "type": "code", "status": "succeeded", "attempt": 1 } });
    h.record(persisted_run(&child, "run-2", json!({ "parentRunId": "run-1", "depth": 1, "blocks": blocks }))).await;
    let attempt = h.run_store.attempt_dir("run-2", "c", 1).await.unwrap();
    fs::write_file(&rt::path::join(&[&attempt, "stdout.log"]), "given hunter22\n").await.unwrap();
    let log = async || h.get(workflow_routes::node_log("run-2", "c")).await;
    let refused = async |missing: &str| {
        let log = log().await;
        assert_eq!(log.status_code, 404);
        let message =
            format!("The log of run run-2 cannot be shown: {missing} is no longer on record, so its secrets cannot be redacted.");
        assert_eq!(json::parse(log.body()).unwrap(), json!({ "error": { "code": "RUN_NOT_FOUND", "message": message } }));
    };
    assert_eq!(log().await.body(), "given «secret:KEY»\n");
    h.service.delete(&parent.id, None, None).await.unwrap();
    h.secrets.delete_for_workflow(&parent.id).await.unwrap();
    refused("the workflow of run run-1").await;
    h.run_store.delete_for_workflow(&parent.id, None).await.unwrap();
    refused("run run-1, which started it,").await;
    h.close().await;
}

/// log follow streams as the file grows and redacts a secret split across writes
#[rt::test]
async fn log_follow_redacts_a_secret_split_across_writes() {
    let h = harness().await;
    let engine = h.set_engine();
    let workflow = h.create_workflow(json!({})).await;
    h.secrets.set("KEY", "hunter22", Some(&workflow.id)).await.unwrap();
    h.record(persisted_run(&workflow, "run-1", json!({ "status": "running" }))).await;
    let log_path = h.dir.write("logs/stdout.log", "first line\n");
    engine.log_path.replace(Some(log_path.clone()));
    engine.live.set(true);
    // A read that begins with the file at `token=hun` got just that; it is over once the next one begins.
    let read_partial = Deferred::<()>::new();
    let (partial, watched, reading) = (read_partial.clone(), log_path.clone(), Cell::new(false));
    let half = "first line\ntoken=hun".len() as i64;
    let _reads = hold_file_calls(move |call, _| {
        if call == "read" {
            if reading.get() {
                partial.resolve(());
            }
            reading.set(fs::sync::stat(&watched).is_ok_and(|stat| stat.size == half));
        }
        Box::pin(async { Ok(()) })
    });

    let origin = h.app.listen((0, "127.0.0.1")).await.unwrap();
    let url = Url::parse(&format!("{origin}{}?follow=1", workflow_routes::node_log("run-1", "c"))).unwrap();
    let response = rt::http::get(RequestOptions::from_url(&url)).unwrap().response().await.unwrap();
    assert_eq!(response.status_code(), 200);
    assert!(response.header("content-type").unwrap().contains("text/plain"));
    let mut chunks: Vec<String> = Vec::new();
    let mut body = response.iter();
    while let Some(chunk) = body.next().await {
        chunks.push(String::from_utf8(chunk.unwrap().to_vec()).unwrap());
        // The first chunk is the file's head: a live log's last bytes (a possible secret prefix) are held back until more arrives or the
        // log stops growing.
        if chunks.len() == 1 {
            // The writer continues while the client follows, splitting the secret across two writes.
            let (engine, log_path, read_partial) = (engine.clone(), log_path.clone(), read_partial.promise());
            rt::spawn(async move {
                fs::append_file(&log_path, "token=hun").await.unwrap();
                read_partial.await;
                fs::append_file(&log_path, "ter22 end\n").await.unwrap();
                engine.live.set(false);
            })
            .detach();
        }
    }
    assert_eq!(chunks.concat(), "first line\ntoken=«secret:KEY» end\n");
    assert!(!chunks.iter().any(|chunk| chunk.contains("hun") && !chunk.contains("«secret")), "no half of the secret leaked");
    h.close().await;
}

/// an engine refusal keeps its status, code and problems (never a generic 500)
#[rt::test]
async fn an_engine_refusal_keeps_its_status_code_and_problems() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    let engine = h.set_engine();
    let problems: Vec<WorkflowProblem> = json::from_value(json!([{ "severity": "error", "code": "schema", "message": "x" }])).unwrap();
    let invalid = WorkflowEngineError::new(400, WorkflowErrorCode::InvalidWorkflow, "The workflow has errors: x");
    engine.run_error.replace(Some(WorkflowEngineError { problems: Some(problems), ..invalid }.into()));
    engine.test_error.replace(Some(WorkflowEngineError::new(503, WorkflowErrorCode::EngineUnavailable, "stopping").into()));
    let run = h.post(format!("/api/workflows/{}/run", workflow.id), json!({})).await;
    assert_eq!(run.status_code, 400);
    let problem = json!({ "severity": "error", "code": "schema", "message": "x" });
    assert_eq!(body_of(&run), json!({ "error": { "code": "INVALID_WORKFLOW", "message": "The workflow has errors: x", "problems": [problem] } }));
    let tested = h.inject(Inject::post(format!("/api/workflows/{}/nodes/c/test", workflow.id))).await;
    refused(&tested, 503, "ENGINE_UNAVAILABLE");
    h.close().await;
}

/// an INVALID_INPUT refusal carries every input error
#[rt::test]
async fn an_invalid_input_refusal_carries_every_input_error() {
    let h = harness().await;
    let workflow = h.create_workflow(json!({})).await;
    let engine = h.set_engine();
    let input_errors = json!([{ "input": "env", "message": "input `env` must be one of: stg, prd (got \"dev\")" }, { "message": "1 more" }]);
    let typed: Vec<WorkflowInputError> = json::from_ref(&input_errors).unwrap();
    let message = "The input does not fit the workflow's inputs: …";
    let refusal = WorkflowEngineError { input_errors: Some(typed), ..WorkflowEngineError::new(400, WorkflowErrorCode::InvalidInput, message) };
    engine.run_error.replace(Some(refusal.into()));
    let run = h.post(format!("/api/workflows/{}/run", workflow.id), json!({ "input": { "env": "dev" } })).await;
    assert_eq!(run.status_code, 400);
    assert_eq!(body_of(&run), json!({ "error": { "code": "INVALID_INPUT", "message": message, "inputErrors": input_errors } }));
    h.close().await;
}

/// DELETE of a secret refuses prototype names and unknown workflows
#[rt::test]
async fn delete_of_a_secret_refuses_prototype_names() {
    let h = harness().await;
    refused(&h.inject(Inject::delete("/api/workflow-secrets/hasOwnProperty?workflowId=__proto__")).await, 404, "WORKFLOW_NOT_FOUND");
    assert_eq!(h.inject(Inject::delete("/api/workflow-secrets/hasOwnProperty")).await.status_code, 400);
    h.close().await;
}

/// write routes take a body past 1 MiB, and one past their limit answers LIMIT_EXCEEDED
#[rt::test]
async fn write_routes_take_a_body_past_1_mib() {
    let h = harness().await;
    let accepted = h.post(workflow_routes::VALIDATE, json!({ "workflow": { "name": "W", "description": "x".repeat(1_500_000) } })).await;
    assert_eq!(accepted.status_code, 200, "1.5 MiB reaches the handler");
    refused(&h.post(workflow_routes::CREATE, json!({ "name": "W", "description": "x".repeat(3_200_000) })).await, 413, "LIMIT_EXCEEDED");
    h.close().await;
}

/// a write route refuses a body that is not JSON as the request's fault, never a 500
#[rt::test]
async fn a_write_route_refuses_a_body_that_is_not_json() {
    let h = harness().await;
    let send = async |payload: &str, r#type: &str| {
        h.inject(Inject::post(workflow_routes::CREATE).header("content-type", r#type).payload(payload.to_owned())).await
    };
    for payload in ["{bad", ""] {
        let answer = send(payload, "application/json").await;
        assert_eq!(answer.status_code, 400);
        assert_eq!(body_of(&answer), json!({ "error": { "code": "INVALID_REQUEST", "message": "The request body is not valid JSON." } }));
    }
    refused(&send("<a/>", "application/xml").await, 415, "INVALID_REQUEST");
    h.close().await;
}

/// account-preview refuses a chain entry it cannot read (400, never 500)
#[rt::test]
async fn account_preview_refuses_a_chain_entry_it_cannot_read() {
    let h = harness().await;
    h.set_engine();
    refused(&h.post(workflow_routes::ACCOUNT_PREVIEW, json!({ "chain": [null] })).await, 400, "INVALID_REQUEST");
    h.close().await;
}

/// Records what it is asked to delete.
#[derive(Default)]
struct Projects(RefCell<Vec<String>>);
#[async_trait(?Send)]
impl ProjectOps for Projects {
    async fn resolve_existing(&self, _project_path: &str) -> Result<Option<ProjectContext>> {
        Err(Error::type_error("projects.resolveExisting is not a function"))
    }
    async fn create_temp(&self, _input: CreateTempProject) -> Result<ProjectContext> {
        Err(Error::type_error("projects.createTemp is not a function"))
    }
    async fn delete_project(&self, path: &str) -> Result<()> {
        self.0.borrow_mut().push(path.into());
        Ok(())
    }
    fn temp_path_for(&self, workspace: &str, name: &str) -> String {
        format!("{workspace}/{name}")
    }
    async fn git_status_short(&self, _path: &str, _max_bytes: i64) -> Result<String> {
        Err(Error::type_error("projects.gitStatusShort is not a function"))
    }
    async fn current_branch(&self, _path: &str) -> Result<Option<String>> {
        Err(Error::type_error("projects.currentBranch is not a function"))
    }
}

/// the delete cascade keeps a run record whose temp project it could not delete; deletes it directly when it can
#[rt::test(paused)]
async fn the_delete_cascade_keeps_a_record_whose_temp_project_stays() {
    const NOW: &str = "2026-09-28T12:00:00.000Z";
    for with_projects in [false, true] {
        let projects = Rc::new(Projects::default());
        let deleting: Rc<dyn ProjectOps> = projects.clone();
        let h = harness_with(HarnessOptions { projects: with_projects.then_some(deleting), principals: false }).await;
        let workflow = h.create_workflow(json!({})).await;
        let temp_project = json!({ "path": "/w/ws/wf-kept", "deleted": false, "deleteAfter": "2026-10-01T00:00:00.000Z" });
        h.record(persisted_run(&workflow, "kept", json!({ "status": "failed", "tempProject": temp_project }))).await;
        h.record(persisted_run(&workflow, "plain", json!({ "status": "succeeded" }))).await;
        rt::time::mock_now(rt::date::parse(NOW) as i64);
        let response = h.inject(Inject::delete(workflow_routes::workflow(&workflow.id))).await;
        assert_eq!(response.status_code, 204);
        assert!(h.run_store.load("plain").await.unwrap().is_none());
        let kept = h.run_store.load("kept").await.unwrap();
        if with_projects {
            assert_eq!(*projects.0.borrow(), ["/w/ws/wf-kept"]);
            assert!(kept.is_none());
        } else {
            let kept = json::to_value(&kept.expect("the only record naming the directory stays"));
            assert_eq!(kept["tempProject"]["deleted"], false);
            assert_eq!(kept["tempProject"]["deleteAfter"], NOW, "due for the sweeper now");
            assert!(h.run_store.workflow_ids().contains(&workflow.id), "the sweeper still finds it");
        }
        h.close().await;
    }
}

// ---- Expression preview ----------------------------------------------------------------------------

const SECRET: &str = "SuperSecret1";

/// Start → Claude, Start → Count; Claude + Count → Join → Final; one finished run of it on record.
struct PreviewHarness {
    h: Harness,
    workflow: Workflow,
}
/// An expression preview's answer.
struct Previewed {
    status: i64,
    body: Value,
    raw: String,
}
impl Previewed {
    /// `results[i][field]`; `Null` when absent.
    fn at(&self, i: usize, field: &str) -> &Value {
        &self.body["results"][i][field]
    }
    fn texts(&self) -> Vec<String> {
        texts(&self.body["results"], "text")
    }
}

async fn preview_of(h: &Harness, id: &str, body: Value) -> Previewed {
    let response = h.post(workflow_routes::expression_preview(id), body).await;
    Previewed { status: response.status_code, body: body_of(&response), raw: response.body().to_owned() }
}
impl PreviewHarness {
    async fn preview(&self, body: Value) -> Previewed {
        preview_of(&self.h, &self.workflow.id, body).await
    }
}

async fn preview_harness() -> PreviewHarness {
    let h = harness().await;
    h.secrets.set("API_TOKEN", SECRET, None).await.unwrap();
    let workflow = h
        .create_workflow(json!({
            "nodes": [
                { "id": "t", "type": "trigger.manual", "name": "Start" },
                { "id": "a", "type": "code", "name": "Claude" },
                { "id": "b", "type": "code", "name": "Count" },
                { "id": "m", "type": "merge", "name": "Join" },
                { "id": "f", "type": "code", "name": "Final" }
            ],
            "edges": [
                { "source": "t", "target": "a" },
                { "source": "t", "target": "b" },
                { "source": "a", "target": "m" },
                { "source": "b", "target": "m" },
                { "source": "m", "target": "f" }
            ]
        }))
        .await;
    let run = json!({
        "triggerPayload": { "kind": "manual", "input": { "n": 5 } },
        "blocks": {
            "t": block("t", "Start", "trigger.manual", json!({ "kind": "manual", "input": { "n": 5 } })),
            "a": block("a", "Claude", "code", json!({ "text": format!("Hello token={SECRET} end"), "score": 3 })),
            "b": block("b", "Count", "code", json!(42)),
            "m": block("m", "Join", "merge", json!({ "Claude": { "score": 3 }, "Count": 42 })),
            "f": block("f", "Final", "code", json!("done"))
        }
    });
    h.record(persisted_run(&workflow, "run-1", run)).await;
    PreviewHarness { h, workflow }
}

fn len(value: &Value) -> usize {
    value.as_array().unwrap_or_else(|| panic!("no array: {value}")).len()
}

/// expression preview: returns node-relative data, missing/error state and source metadata
#[rt::test]
async fn preview_returns_node_relative_data_and_its_source() {
    let p = preview_harness().await;
    let templates = ["Score: {{ nodes.Claude.output.score }}", "{{ nodes.Claude.output.nope }}", "{{ nodes.Claude. }}"];
    let res = p.preview(json!({ "node": "Final", "templates": templates })).await;
    assert_eq!(res.status, 200, "{}", res.raw);
    assert_eq!(res.body["results"][0], json!({ "text": "Score: 3", "bytes": 8, "warnings": [], "errors": [] }));
    assert_eq!(res.at(1, "text"), "");
    assert_eq!(len(res.at(1, "warnings")), 1);
    assert_eq!(len(res.at(2, "errors")), 1);
    assert_eq!(res.at(2, "text"), "{{ nodes.Claude. }}");
    assert_eq!(*res.at(2, "warnings"), json!([]), "a parse error is in errors, not repeated in warnings");
    let source = json!({
        "run": "reached-node", "runId": "run-1", "runStatus": "succeeded", "runTest": false, "runQueuedAt": "2026-09-28T10:00:00.000Z", "pinned": []
    });
    assert_eq!(res.body["source"], source);
    assert_eq!(res.body["node"], json!({ "id": "f", "name": "Final", "type": "code" }));
    let available = &res.body["available"];
    assert_eq!(keys(&available["nodes"]), ["Claude", "Count", "Join", "Start"], "Final itself is not readable from its own point of view");
    let claude = json!({ "status": "succeeded", "output": { "type": "object", "keys": { "text": "string", "score": "number" } } });
    assert_eq!(available["nodes"]["Claude"], claude);
    assert_eq!(available["nodes"]["Count"]["output"], json!({ "type": "number" }));
    assert_eq!(available["input"], json!({ "type": "object", "keys": { "Claude": "object (1 keys)", "Count": "number" } }));
    assert_eq!(available["secrets"], json!(["API_TOKEN"]));
    assert_eq!((&available["project"]["name"], &available["project"]["workspace"]), (&json!("app"), &json!("ws")));
    p.h.close().await;
}

/// expression preview: secrets render as placeholders and a secret inside an output is redacted
#[rt::test]
async fn preview_redacts_secrets() {
    let p = preview_harness().await;
    for mode in ["text", "value"] {
        let templates = [
            "{{ secrets.API_TOKEN }}".to_owned(),
            "{{ nodes.Claude.output.text }}".to_owned(),
            "{{ nodes.Claude.output | json }}".to_owned(),
            "{{ nodes.Claude.output.text | upper }}".to_owned(),
            "{{ nodes.Claude.output }}".to_owned(),
            format!("literal {SECRET}"),
        ];
        let res = p.preview(json!({ "node": "Join", "mode": mode, "templates": templates })).await;
        assert_eq!(res.status, 200, "{}", res.raw);
        assert!(!res.raw.contains(SECRET), "{mode}: the secret value never leaves");
        assert!(!res.raw.contains(&SECRET.to_uppercase()), "{mode}: a transformed secret value never leaves either");
        if mode == "text" {
            assert_eq!(res.at(0, "text"), "«secret:API_TOKEN»");
            assert_eq!(res.at(1, "text"), "Hello token=«secret:API_TOKEN» end");
        } else {
            assert_eq!(res.at(0, "value"), "«secret:API_TOKEN»");
            assert_eq!(*res.at(4, "value"), json!({ "text": "Hello token=«secret:API_TOKEN» end", "score": 3 }));
        }
    }
    p.h.close().await;
}

/// expression preview: the block's point of view decides input; several inputs are keyed by name
#[rt::test]
async fn preview_input_is_the_blocks_own() {
    let p = preview_harness().await;
    let templates = ["{{ input.input.n }}", "{{ nodes.Final.output }}", "{{ nodes.Claude.output }}"];
    let from_claude = p.preview(json!({ "node": "a", "templates": templates })).await;
    assert_eq!(from_claude.at(0, "text"), "5");
    assert_eq!(from_claude.at(1, "text"), "");
    assert!(len(from_claude.at(1, "warnings")) > 0);
    assert!(len(from_claude.at(2, "warnings")) > 0);
    let from_join = p.preview(json!({ "node": "Join", "mode": "value", "templates": ["{{ input }}", "{{ input.Count }}"] })).await;
    let input = json!({ "Claude": { "text": "Hello token=«secret:API_TOKEN» end", "score": 3 }, "Count": 42 });
    assert_eq!(*from_join.at(0, "value"), input);
    assert_eq!(from_join.at(1, "value"), 42);
    assert_eq!(p.preview(json!({ "node": "Final", "templates": ["{{ input.Count }}"] })).await.texts(), ["42"]);
    let none = p.preview(json!({ "templates": ["{{ input }}"] })).await;
    assert_eq!(none.body.get("node"), Some(&Value::Null));
    p.h.close().await;
}

/// expression preview: value mode keeps a number a number and says when nothing was read
#[rt::test]
async fn preview_value_mode_keeps_a_number_a_number() {
    let p = preview_harness().await;
    let templates =
        ["{{ nodes.Count.output }}", " {{ nodes.Count.nope }} ", "n={{ nodes.Count.output }}", "{{ nodes.Join.output.Count | json }}"];
    let res = p.preview(json!({ "node": "Final", "mode": "value", "templates": templates })).await;
    assert_eq!(res.body["results"][0], json!({ "value": 42, "valueType": "number", "bytes": 2, "warnings": [], "errors": [] }));
    assert_eq!(res.at(1, "missing"), true);
    assert!(res.body["results"][1].get("value").is_none());
    assert_eq!(len(res.at(1, "warnings")), 1);
    assert_eq!((res.at(2, "value"), res.at(2, "valueType")), (&json!("n=42"), &json!("string")));
    assert_eq!((res.at(3, "value"), res.at(3, "valueType")), (&json!("42"), &json!("string")));
    p.h.close().await;
}

/// expression preview: pinned outputs replace recorded ones; with no run they are the only data
#[rt::test]
async fn preview_pinned_outputs_replace_recorded_ones() {
    let p = preview_harness().await;
    let pin = |node: &str, output: Value| json!({ "op": "set_pinned", "node": node, "output": output });
    let ops = [pin("Count", json!(7)), pin("Final", json!("pinned-final"))];
    p.h.service.patch(&p.workflow.id, &json!({ "revision": p.workflow.revision, "ops": ops })).await.unwrap();
    let templates = ["{{ nodes.Count.output }}", "{{ input.Count }}", "{{ nodes.Claude.output.score }}"];
    let res = p.preview(json!({ "node": "Join", "usePinned": true, "templates": templates })).await;
    assert_eq!(res.texts(), ["7", "7", "3"]);
    assert_eq!(res.body["source"]["pinned"], json!(["Count"]), "Final is downstream of Join: its pin is never read");
    assert_eq!(p.preview(json!({ "node": "Join", "templates": ["{{ nodes.Count.output }}"] })).await.texts(), ["42"]);

    let bare = p.h.create_workflow(json!({ "name": "Bare" })).await;
    let ops = [pin("Run", json!({ "ok": true }))];
    p.h.service.patch(&bare.id, &json!({ "revision": bare.revision, "ops": ops })).await.unwrap();
    let none = preview_of(&p.h, &bare.id, json!({ "templates": ["{{ nodes.Run.output.ok }}"] })).await;
    assert_eq!(none.body["source"]["run"], "none");
    assert_eq!(none.texts(), [""]);
    let pinned_only = json!({ "usePinned": true, "templates": ["{{ nodes.Run.output.ok }}|{{ trigger.kind }}"] });
    let pinned_only = preview_of(&p.h, &bare.id, pinned_only).await;
    assert_eq!(pinned_only.texts(), ["true|manual"]);
    assert_eq!(pinned_only.body["source"], json!({ "run": "none", "runId": null, "pinned": ["Run"] }));
    p.h.close().await;
}

/// expression preview: the default run is the latest that reached the block; big outputs are read whole
#[rt::test]
async fn preview_default_run_is_the_latest_that_reached_the_block() {
    let p = preview_harness().await;
    let whole = json!({ "text": "w".repeat(80 * 1024), "tail": "end" });
    let output_file = p.h.run_store.write_output_file("run-2", "a", 1, &whole).await.unwrap();
    let run = json!({
        "queuedAt": "2026-09-28T11:00:00.000Z",
        "status": "failed",
        "blocks": {
            "t": block("t", "Start", "trigger.manual", json!({ "kind": "manual", "input": null })),
            "a": with(block("a", "Claude", "code", json!("preview…")), json!({ "outputTruncated": true, "outputFile": output_file })),
            "b": { "nodeId": "b", "name": "Count", "type": "code", "status": "failed", "attempt": 1, "error": { "kind": "exit_code", "message": "exit 1" } },
            "m": { "nodeId": "m", "name": "Join", "type": "merge", "status": "running", "attempt": 1 },
            "f": { "nodeId": "f", "name": "Final", "type": "code", "status": "pending", "attempt": 0 }
        }
    });
    p.h.record(persisted_run(&p.workflow, "run-2", run)).await;
    p.h.record(persisted_run(&p.workflow, "run-3", json!({ "queuedAt": "2026-09-28T12:00:00.000Z", "status": "skipped", "blocks": {} }))).await;
    let of_final = p.preview(json!({ "node": "Final", "templates": ["{{ nodes.Count.output }}"] })).await;
    assert_eq!((&of_final.body["source"]["runId"], &of_final.body["source"]["run"]), (&json!("run-1"), &json!("reached-node")));
    let templates = ["{{ nodes.Claude.output.tail }}", "{{ nodes.Count.status }}: {{ nodes.Count.error.message }}"];
    let of_join = p.preview(json!({ "node": "Join", "templates": templates })).await;
    assert_eq!(of_join.body["source"]["runId"], "run-2");
    assert_eq!(of_join.texts(), ["end", "failed: exit 1"]);
    assert_eq!(of_join.body["available"]["nodes"]["Count"]["error"], "exit_code: exit 1");
    let requested = p.preview(json!({ "node": "Final", "runId": "run-2", "templates": ["{{ nodes.Claude.output.tail }}"] })).await;
    assert_eq!(requested.body["source"]["run"], "requested");
    assert_eq!(requested.texts(), ["end"]);
    let json_of = "{{ nodes.Claude.output | json }}";
    let big = p.preview(json!({ "templates": [json_of], "runId": "run-2" })).await;
    assert!(big.body["results"][0].get("truncated").is_none());
    let huge = p.preview(json!({ "templates": [json_of.repeat(4)], "runId": "run-2" })).await;
    assert_eq!(huge.at(0, "truncated"), true);
    assert!(huge.at(0, "bytes").as_i64().unwrap() >= 256 * 1024, "a render stopped at the cap reports at least the cap");
    p.h.close().await;
}

/// expression preview: refusals use the workflow error codes
#[rt::test]
async fn preview_refusals_use_the_workflow_error_codes() {
    let p = preview_harness().await;
    let other = p.h.create_workflow(json!({ "name": "Other" })).await;
    p.h.record(persisted_run(&other, "run-other", json!({}))).await;
    let own = p.workflow.id.as_str();
    for (body, code, status, id) in [
        (json!({ "templates": ["x"] }), "WORKFLOW_NOT_FOUND", 404, "nope"),
        (json!({ "templates": ["x"], "node": "Nobody" }), "NODE_NOT_FOUND", 404, own),
        (json!({ "templates": ["x"], "runId": "nope" }), "RUN_NOT_FOUND", 404, own),
        (json!({ "templates": ["x"], "runId": "run-other" }), "RUN_NOT_FOUND", 404, own),
        (json!({ "templates": [] }), "INVALID_REQUEST", 400, own),
        (json!({ "templates": ["x"], "mode": "raw" }), "INVALID_REQUEST", 400, own),
    ] {
        let res = preview_of(&p.h, id, body.clone()).await;
        assert_eq!((res.status, &res.body["error"]["code"]), (status, &json!(code)), "{body}");
    }
    p.h.close().await;
}

/// expression preview: a block name containing a secret value stays readable (only values are redacted)
#[rt::test]
async fn preview_a_block_name_containing_a_secret_stays_readable() {
    let h = harness().await;
    h.secrets.set("DEPLOY_WORD", "deploy", None).await.unwrap();
    h.secrets.set("PATH_WORD", "path", None).await.unwrap();
    let workflow = h
        .create_workflow(json!({
            "nodes": [
                { "id": "t", "type": "trigger.manual", "name": "Start" },
                { "id": "d", "type": "code", "name": "deployStaging" },
                { "id": "c", "type": "code", "name": "Count" },
                { "id": "m", "type": "merge", "name": "Join" }
            ],
            "edges": [
                { "source": "t", "target": "d" },
                { "source": "t", "target": "c" },
                { "source": "d", "target": "m" },
                { "source": "c", "target": "m" }
            ]
        }))
        .await;
    let blocks = json!({
        "t": block("t", "Start", "trigger.manual", json!({ "kind": "manual", "input": null })),
        "d": block("d", "deployStaging", "code", json!({ "url": "https://x/deploy/1", "ok": true })),
        "c": block("c", "Count", "code", json!(1))
    });
    h.record(persisted_run(&workflow, "run-1", json!({ "blocks": blocks }))).await;
    let templates =
        ["{{ nodes.deployStaging.output.ok }}", "{{ input.deployStaging.ok }}", "{{ nodes.deployStaging.output.url }}", "{{ project.path }}"];
    let res = preview_of(&h, &workflow.id, json!({ "node": "Join", "mode": "value", "templates": templates })).await;
    assert_eq!(res.status, 200, "{}", res.raw);
    let values: Vec<&Value> = (0..4).map(|i| res.at(i, "value")).collect();
    assert_eq!(values, [&json!(true), &json!(true), &json!("https://x/«secret:DEPLOY_WORD»/1"), &json!("/w/ws/app")]);
    assert!(res.body["available"]["nodes"]["deployStaging"].is_object(), "the outline lists the block by its name");
    assert_eq!(keys(&res.body["available"]["input"]["keys"]), ["Count", "deployStaging"]);
    h.close().await;
}

/// expression preview: a starting block of a workflow with no trigger reads the run's input (engine computeForced)
#[rt::test]
async fn preview_a_starting_block_with_no_trigger_reads_the_runs_input() {
    let h = harness().await;
    let nodes = json!([{ "id": "a", "type": "code", "name": "First" }, { "id": "b", "type": "code", "name": "Second" }]);
    let workflow = h.create_workflow(json!({ "nodes": nodes, "edges": [{ "source": "a", "target": "b" }] })).await;
    let preview = async |body: Value| preview_of(&h, &workflow.id, body).await;
    let none = preview(json!({ "node": "First", "mode": "value", "templates": ["{{ input }}"] })).await;
    assert_eq!(none.body["results"][0].get("value"), Some(&Value::Null), "no run: a test run's manual input, null");
    let run = json!({
        "triggerPayload": { "kind": "manual", "input": { "n": 9 } },
        "blocks": { "a": block("a", "First", "code", json!({ "doubled": 18 })) }
    });
    h.record(persisted_run(&workflow, "run-1", run)).await;
    assert_eq!(preview(json!({ "node": "First", "templates": ["{{ input.n }}"] })).await.texts(), ["9"]);
    assert_eq!(preview(json!({ "node": "Second", "templates": ["{{ input.doubled }}", "{{ input.n }}"] })).await.texts(), ["18", ""]);

    // With a trigger, a block nothing is wired into receives nothing, and says so.
    let nodes = json!([{ "id": "t", "type": "trigger.manual", "name": "Start" }, { "id": "a", "type": "code", "name": "Loose" }]);
    let triggered = h.create_workflow(json!({ "name": "Triggered", "nodes": nodes, "edges": [] })).await;
    h.record(persisted_run(&triggered, "run-t", json!({ "triggerPayload": { "kind": "manual", "input": { "n": 9 } } }))).await;
    let loose = preview_of(&h, &triggered.id, json!({ "node": "Loose", "templates": ["{{ input.n }}"] })).await;
    assert_eq!(loose.texts(), [""]);
    h.close().await;
}

/// expression preview: rendering stops at the byte cap and parse errors are deduplicated and capped
#[rt::test]
async fn preview_rendering_stops_at_the_byte_cap() {
    let p = preview_harness().await;
    // The recorded node data already expands past 256 KiB at this size.
    let template = "{{ nodes | json }}".repeat(1_024);
    let res = p.preview(json!({ "node": "Final", "templates": [template], "mode": "text" })).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.at(0, "truncated"), true);
    assert!(res.at(0, "text").as_str().unwrap().len() <= 256 * 1024);
    let valued = p.preview(json!({ "node": "Final", "templates": [format!("x{template}")], "mode": "value" })).await;
    assert_eq!(valued.at(0, "truncated"), true);
    assert!(valued.body["results"][0].get("value").is_none());

    let broken = (0..100).map(|i| format!("{{{{ bad{i} }}}}")).collect::<Vec<_>>().join(" ") + &" {{ bad0 }}".repeat(5);
    let errors = p.preview(json!({ "templates": [broken] })).await;
    assert_eq!(len(errors.at(0, "errors")), 50);
    assert_eq!(errors.at(0, "errorsOmitted"), 50);
    assert_eq!(errors.at(0, "errors").as_array().unwrap().iter().map(Value::to_string).collect::<IndexSet<_>>().len(), 50);
    assert_eq!(*errors.at(0, "warnings"), json!([]));
    p.h.close().await;
}

/// expression preview: without a block, a queued newest run gives way to the newest with finished blocks
#[rt::test]
async fn preview_a_queued_newest_run_gives_way_to_one_with_finished_blocks() {
    let p = preview_harness().await;
    let run = json!({
        "queuedAt": "2026-09-28T12:00:00.000Z",
        "status": "queued",
        "blocks": { "t": { "nodeId": "t", "name": "Start", "type": "trigger.manual", "status": "pending", "attempt": 0 } }
    });
    p.h.record(persisted_run(&p.workflow, "run-queued", run)).await;
    let res = p.preview(json!({ "templates": ["{{ nodes.Count.output }}"] })).await;
    assert_eq!((&res.body["source"]["runId"], &res.body["source"]["run"]), (&json!("run-1"), &json!("latest")));
    assert_eq!(res.texts(), ["42"]);
    p.h.close().await;
}

fn step_agent() -> CallerPrincipal {
    AgentPrincipal { thread_id: "thread-7".into(), project_path: "/w/ws/app".into(), ..Default::default() }.into()
}
/// A step report as `principal`.
async fn report_as(h: &Harness, principal: &CallerPrincipal, payload: Value) -> InjectResponse {
    let minted = mint_principal_token(principal);
    let request = Inject::post(workflow_routes::STEP_REPORT).payload(payload).header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str());
    let response = h.inject(request).await;
    minted.release();
    response
}

/// report_step_result's route: only an in-chat agent principal reports, as itself; the engine judges the rest
#[rt::test]
async fn only_an_in_chat_agent_reports_a_step_as_itself() {
    let h = harness_with(HarnessOptions { principals: true, projects: None }).await;
    let engine = h.set_engine();
    let body = json!({ "outcome": "approved", "summary": "ok", "sessionId": "someone-else" });
    // The GUI / a REST client / any caller without an agent principal is not a workflow step.
    let as_user = h.post(workflow_routes::STEP_REPORT, body.clone()).await;
    assert_eq!(as_user.status_code, 403);
    let refusal = json!({ "code": "NOT_A_WORKFLOW_STEP", "message": "This chat is not a workflow step that reports a result." });
    assert_eq!(body_of(&as_user)["error"], refusal);
    let external = CallerPrincipal::External { credential_id: Some("cred_x".into()) };
    assert_eq!(report_as(&h, &external, body.clone()).await.status_code, 403);
    assert!(engine.calls.borrow().is_empty());
    let as_agent = report_as(&h, &step_agent(), body).await;
    assert_eq!(as_agent.status_code, 200, "{}", as_agent.body());
    assert_eq!(*engine.calls.borrow(), ["report:thread-7"], "the session is the principal's, never the body's");
    assert_eq!(body_of(&as_agent)["report"]["sessionId"], "thread-7");
    assert_eq!(code_of(&report_as(&h, &step_agent(), json!([1])).await), "INVALID_REQUEST");
    h.close().await;
}

/// report_step_result's route without the engine: 503
#[rt::test]
async fn a_step_report_without_the_engine_is_503() {
    let h = harness_with(HarnessOptions { principals: true, projects: None }).await;
    refused(&report_as(&h, &step_agent(), json!({ "summary": "x" })).await, 503, "ENGINE_UNAVAILABLE");
    h.close().await;
}
