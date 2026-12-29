//! Port of apps/daemon/src/workflows/routes.ts
//!
//! The REST surface, every path in `workflow_routes`. Registered on BOTH transports (the unix socket and the HTTP app, whose
//! global bearer hook gates `/api/*` already). Every refusal is `{error: {code, message, problems?}}` (`WorkflowError`).
//!
//! Definitions and secrets are served by their stores. Runs are the engine's while it is attached; before that, and whenever it is absent,
//! run history, a run's detail and a block's output are read from the run store alone (run.json), so the run view works during boot.
//! Everything that needs the engine to ACT (run, test a block, cancel, delete a temp project, the account preview) answers 503
//! `ENGINE_UNAVAILABLE` while there is none.
//!
//! The log route streams a block's stdout/stderr as plain text, ALWAYS through a redactor built from the workflow's secrets: `?follow=1`
//! holds the reply open (hijacked, like `/events`) and writes each redacted chunk as the file grows until the block's log is no longer live
//! or the client hangs up; without it one window is answered, its position in `X-Log-*` headers.
use super::errors::{WorkflowError, engine_unavailable, invalid_request, node_not_found, run_not_found, workflow_not_found};
use super::expression_preview::{ExpressionPreviewInput, ExpressionPreviewRun, preview_expressions};
use super::gates::state::GateRefusal;
use super::loops::state::storage_attempt;
use super::run_context::{WorkflowEngineError, add_parent_secrets, is_finished_block_status, own_redact_secrets};
use super::run_store::{FileRunStore, persisted_run_to_wire};
use super::secrets::WorkflowSecretsService;
use super::service::WorkflowService;
use super::summary::{WorkflowSummaryDeps, build_workflow_summary};
use futures::StreamExt;
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountPreviewResponse, DecideWorkflowGateRequest, GetWorkflowNodeOutputResponse, GetWorkflowResponse, GetWorkflowRunResponse,
    ListWorkflowGatesQuery, ListWorkflowGatesResponse, ListWorkflowSecretsResponse, ListWorkflowsResponse, ProfileReferencesResponse,
    PromptReferencesResponse, RawNode, RunWorkflowRequest, SchedulePreviewResponse, StepReportArgs, ValidateWorkflowOptions, ValidateWorkflowResponse,
    WORKFLOW_BLOCK_CATALOG, WORKFLOW_BLOCK_GUIDES, WORKFLOW_EXPRESSION_GUIDE, WORKFLOW_NODE_CATEGORY, Workflow, WorkflowBlockStatus,
    WorkflowBlockTypeInfo, WorkflowBlockTypesResponse, WorkflowErrorBody, WorkflowErrorCode, WorkflowErrorDetail, WorkflowExpressionPreviewRunSource,
    WorkflowGateState, WorkflowNode, WorkflowNodeType, WorkflowReference, WorkflowReferenceUse, WorkflowReferencesResponse, WorkflowRunStartedBy, WorkflowRunStatus,
    WorkflowRunSummary, WorkflowRunTempProject, WorkflowSummary, is_gate_waiting, is_run_active, next_runs, output_handles, parse_expression_preview_request,
    validate_cron, validate_workflow, workflow_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_config_3::config_pkg::{
    AGENT_CHAIN_ENTRY_SCHEMA, AGENT_CONFIG_SCHEMA, AgentChainEntry, CODE_CONFIG_SCHEMA, GATE_CONFIG_SCHEMA, HTTP_CONFIG_SCHEMA, IF_CONFIG_SCHEMA,
    MERGE_CONFIG_SCHEMA, NOTE_CONFIG_SCHEMA, SHELL_CONFIG_SCHEMA, STOP_CONFIG_SCHEMA, SUB_WORKFLOW_CONFIG_SCHEMA, SWITCH_CONFIG_SCHEMA,
    TRIGGER_GIT_CONFIG_SCHEMA, TRIGGER_MANUAL_CONFIG_SCHEMA, TRIGGER_SCHEDULE_CONFIG_SCHEMA, WAIT_CONFIG_SCHEMA, WORKFLOW_NODE_TYPES,
    WORKFLOW_SECRET_NAME_PATTERN, WorkflowProject,
};
use orq_root_3::workflows::sandbox::log_reader::{FollowLogOptions, LogWindow, ReadLogWindowOptions, follow_log, read_log_window};
use orq_root_3::workflows::sandbox::redact::create_redactor;
use orq_workflows_1::workflows::contracts::{ListRunsOptions, LogStream, PersistedBlockState, ProjectOps, RunCaller, WorkflowEngine};
use rt::abort::AbortController;
use rt::date::Date;
use rt::http::HeaderValue;
use rt::json::{self, Map, Value};
use rt::num::{self, MAX_SAFE_INTEGER};
use rt::path::{join, resolve};
use rt::{Deferred, Error, LocalBoxFuture, Result, str16};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use zod::{JsonSchemaOptions, RefStrategy, Schema, zod_to_json_schema};

/// The project a `?projectPath=` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectPathTarget {
    /// Its path as stored.
    pub path: String,
    /// Its workspace's NAME.
    pub workspace: String,
}

/// Definitions may be 2 MiB (`max_definition_bytes`); a JSON body carrying one needs room around it.
const WORKFLOW_WRITE_BODY_LIMIT: i64 = 3 * 1024 * 1024;

/// Default and maximum page sizes for the run history.
const RUNS_PAGE_DEFAULT: i64 = 20;
const RUNS_PAGE_MAX: i64 = 100;
const LOG_WINDOW_DEFAULT: i64 = 256 * 1024;
const LOG_WINDOW_MAX: i64 = 4 * 1024 * 1024;
const SCHEDULE_PREVIEW_DEFAULT: i64 = 5;
const SCHEDULE_PREVIEW_MAX: i64 = 20;
/// How many recent runs the expression preview searches for one that reached its block.
const PREVIEW_RUN_SEARCH: i64 = 20;
/// How long deleting a workflow waits for its cancelled runs to end.
const CANCEL_WAIT_MS: i64 = 10_000;

/// What [`register_workflow_routes`] needs.
#[derive(Clone)]
pub struct WorkflowRouteDeps {
    pub service: Rc<WorkflowService>,
    pub secrets: Rc<WorkflowSecretsService>,
    pub run_store: Rc<FileRunStore>,
    /// The engine once attached, else `None`. Read per request.
    pub engine: Rc<dyn Fn() -> Option<Rc<dyn WorkflowEngine>>>,
    /// Saved prompt ids, for `POST /api/workflows/validate`.
    pub saved_prompt_ids: Rc<dyn Fn() -> Vec<String>>,
    /// Resolves `GET /api/workflows?projectPath=` to the project it names, or `None` when it is not a `<workspaces>/<ws>/<project>` path.
    /// Also names the workspace of a referencing workflow's project.
    pub project_path_filter: Rc<dyn Fn(&str) -> Option<ProjectPathTarget>>,
    /// Deletes a kept temporary project when the engine cannot (not attached yet, or its delete failed): the delete cascade must not drop
    /// the only record naming a directory it left behind. Only `delete_project` is used.
    pub projects: Option<Rc<dyn ProjectOps>>,
    /// Brings the agent catalogue validation reads (`service.catalog()`) up to date (bounded, never fails) before a write or a validate is
    /// judged against it.
    pub agent_catalog_ready: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>>,
}

fn log_not_redactable(run_id: &str, missing: &str) -> rt::Error {
    let run = str16::excerpt(run_id, 120);
    let message = format!("The log of run {run} cannot be shown: {missing} is no longer on record, so its secrets cannot be redacted.");
    WorkflowError::new(404, WorkflowErrorCode::RunNotFound, message).into()
}

impl WorkflowRouteDeps {
    /// Up-to-date agent catalogue before a definition is judged (a no-op without one).
    async fn catalog_ready(&self) {
        if let Some(ready) = &self.agent_catalog_ready {
            ready().await;
        }
    }

    fn require_engine(&self) -> Result<Rc<dyn WorkflowEngine>> {
        (self.engine)().ok_or_else(|| engine_unavailable().into())
    }

    /// The summary of a run the store or the engine knows: what redaction and ownership read.
    async fn require_run_summary(&self, run_id: &str) -> Result<WorkflowRunSummary> {
        if let Some(known) = self.run_store.summary_of(run_id) {
            return Ok(known);
        }
        let summary = match (self.engine)() {
            Some(engine) => engine.get_run(run_id).await?.map(|run| run.summary),
            None => self.run_store.load(run_id).await?.map(|run| run.summary),
        };
        summary.ok_or_else(|| run_not_found(run_id).into())
    }

    /// What a run's log is redacted with: what the run redacts of its own, and what the runs above it do (a parent can render a secret into a
    /// child's input). Refused while one of them, or its workflow (whose secrets went with it), is no longer on record: the log would show
    /// those secrets.
    async fn log_secrets_of(&self, run: WorkflowRunSummary) -> Result<IndexMap<String, String>> {
        let redacted_by = async |above: &WorkflowRunSummary| {
            if self.service.get(&above.workflow_id).is_none() {
                return Err(log_not_redactable(&run.id, &format!("the workflow of run {}", str16::excerpt(&above.id, 120))));
            }
            let secrets = self.secrets.resolve(&above.workflow_id);
            let stored = self.run_store.load(&above.id).await?;
            let own = stored.map(|stored| own_redact_secrets(&stored.definition, &secrets, stored.secret_expressions.as_deref()));
            Ok(own.unwrap_or(secrets))
        };
        let mut union = redacted_by(&run).await?;
        let mut seen = HashSet::new();
        let mut cursor = run.parent_run_id.clone();
        while let Some(id) = cursor.filter(|id| seen.insert(id.clone())) {
            let above = match self.run_store.summary_of(&id) {
                Some(above) => Some(above),
                None => self.run_store.load(&id).await?.map(|above| above.summary),
            };
            let Some(above) = above else {
                return Err(log_not_redactable(&run.id, &format!("run {}, which started it,", str16::excerpt(&id, 120))));
            };
            add_parent_secrets(&mut union, &redacted_by(&above).await?);
            cursor = above.parent_run_id;
        }
        Ok(union)
    }

    /// The project a `?projectPath=` names, its path resolved.
    fn project_target(&self, project_path: &str) -> Result<ProjectPathTarget> {
        let Some(target) = (self.project_path_filter)(project_path) else {
            return Err(invalid_request("projectPath must be a project directory, <workspaces>/<workspace>/<project>.").into());
        };
        Ok(ProjectPathTarget { path: resolve(&[&target.path]), workspace: target.workspace })
    }

    /// A workflow's rail row: the engine's (live trigger state) when attached, else the store's.
    fn summarize(&self, workflow: &Rc<Workflow>) -> Result<WorkflowSummary> {
        if let Some(engine) = (self.engine)() {
            return engine.summarize(workflow);
        }
        let validation = Some(self.service.validation_options(Some(&workflow.id)));
        Ok(build_workflow_summary(workflow, &WorkflowSummaryDeps { validation, ..WorkflowSummaryDeps::new(self.run_store.clone()) }))
    }

    /// The reference index's row, with its workspace when it is KNOWN: a temp project's, or what `project_path_filter` says (a
    /// reader that hides other workspaces' names treats an unknown workspace as another's).
    fn named(&self, entry: WorkflowReference) -> WorkflowReference {
        let workspace = match &entry.project {
            WorkflowProject::Temp { workspace, .. } => Some(workspace.clone()),
            WorkflowProject::Other(_) => None,
            WorkflowProject::Existing { project_path, .. } => (self.project_path_filter)(project_path).map(|target| target.workspace),
        };
        WorkflowReference { workspace: workspace.filter(|workspace| !workspace.is_empty()), ..entry }
    }
    fn named_use(&self, entry: WorkflowReferenceUse) -> WorkflowReferenceUse {
        WorkflowReferenceUse { reference: self.named(entry.reference), ..entry }
    }

    /// A workflow that does not exist (never did, or was deleted) is a 404, never the global list.
    fn secret_scope(&self, request: &Request) -> Result<Option<String>> {
        let Some(workflow_id) = optional_query(request, "workflowId") else { return Ok(None) };
        if self.service.get(&workflow_id).is_none() {
            return Err(workflow_not_found(&workflow_id).into());
        }
        Ok(Some(workflow_id))
    }
}

fn config_schema(r#type: WorkflowNodeType) -> Option<&'static Schema> {
    Some(match r#type {
        WorkflowNodeType::TriggerManual => &TRIGGER_MANUAL_CONFIG_SCHEMA,
        WorkflowNodeType::TriggerSchedule => &TRIGGER_SCHEDULE_CONFIG_SCHEMA,
        WorkflowNodeType::TriggerGit => &TRIGGER_GIT_CONFIG_SCHEMA,
        WorkflowNodeType::Agent => &AGENT_CONFIG_SCHEMA,
        WorkflowNodeType::Code => &CODE_CONFIG_SCHEMA,
        WorkflowNodeType::Shell => &SHELL_CONFIG_SCHEMA,
        WorkflowNodeType::Http => &HTTP_CONFIG_SCHEMA,
        WorkflowNodeType::If => &IF_CONFIG_SCHEMA,
        WorkflowNodeType::Switch => &SWITCH_CONFIG_SCHEMA,
        WorkflowNodeType::Merge => &MERGE_CONFIG_SCHEMA,
        WorkflowNodeType::Stop => &STOP_CONFIG_SCHEMA,
        WorkflowNodeType::Wait => &WAIT_CONFIG_SCHEMA,
        WorkflowNodeType::Gate => &GATE_CONFIG_SCHEMA,
        WorkflowNodeType::Workflow => &SUB_WORKFLOW_CONFIG_SCHEMA,
        WorkflowNodeType::Note => &NOTE_CONFIG_SCHEMA,
        WorkflowNodeType::Unknown(_) => return None,
    })
}

thread_local! {
    static BLOCK_TYPES_CACHE: RefCell<Option<Payload>> = const { RefCell::new(None) };
}

/// The block catalogue with each type's config as JSON schema (built once).
fn workflow_block_types() -> Payload {
    if let Some(cached) = BLOCK_TYPES_CACHE.with_borrow(Clone::clone) {
        return cached;
    }
    let options = JsonSchemaOptions { ref_strategy: RefStrategy::None, ..Default::default() };
    let types = WORKFLOW_NODE_TYPES
        .iter()
        .filter_map(|&r#type| {
            let entry = WORKFLOW_BLOCK_CATALOG.get(&r#type)?;
            Some(WorkflowBlockTypeInfo {
                r#type,
                category: WORKFLOW_NODE_CATEGORY[&r#type],
                title: entry.title.into(),
                description: entry.description.into(),
                handles: output_handles(&RawNode::new("example", r#type, entry.example.clone())),
                config_schema: zod_to_json_schema(config_schema(r#type)?, &options),
                example: entry.example.clone(),
                output: entry.output.into(),
                guide: WORKFLOW_BLOCK_GUIDES.get(&r#type).cloned(),
            })
        })
        .collect();
    let payload = Payload::json(&WorkflowBlockTypesResponse { types, expression_guide: WORKFLOW_EXPRESSION_GUIDE.clone() });
    BLOCK_TYPES_CACHE.set(Some(payload.clone()));
    payload
}

/// Delete a workflow and everything it owns: the definition first (so no trigger fires it again), then its active runs are cancelled through
/// the engine (when attached: a run of a deleted workflow deletes its own temporary project as it ends), then the temporary projects its
/// FINISHED runs kept (a failed run keeps one `keep_failed_temp_days`, and only its run record would ever sweep it: the record goes next),
/// then its runs and its secrets. An existing project is never touched.
async fn delete_workflow_cascade(deps: &WorkflowRouteDeps, id: &str, revision: Option<i64>, expect_callers: Option<&[String]>) -> Result<()> {
    deps.service.delete(id, revision, expect_callers).await?;
    let engine = (deps.engine)();
    let mut cancelled: Vec<String> = Vec::new();
    if let Some(engine) = &engine {
        for run in deps.run_store.active_for_workflow(id) {
            cancelled.push(run.id.clone());
            if let Err(error) = engine.cancel(&run.id).await {
                rt::console::error(&format!("Failed to cancel workflow run {} {error:?}", run.id));
            }
        }
        // Let the cancelled runs end (bounded): each deletes its own temporary project as it ends, and its sandbox children are killed before
        // the run directory goes.
        if !cancelled.is_empty() {
            let waits: Vec<_> = cancelled
                .iter()
                .map(|run_id| {
                    let (engine, run_id) = (engine.clone(), run_id.clone());
                    rt::spawn(async move { _ = engine.wait_for_run(&run_id).await })
                })
                .collect();
            _ = rt::time::timeout(CANCEL_WAIT_MS, rt::promise::all_settled(waits)).await;
        }
    }
    // The temporary projects the finished runs kept. A run whose project could not be deleted keeps its record (due for the sweeper now): it
    // is the only thing that names the directory.
    let mut keep: IndexSet<String> = IndexSet::new();
    let mut before: Option<String> = None;
    for _page in 0..50 {
        let listing = deps.run_store.list_for_workflow(id, ListRunsOptions { before: before.clone(), limit: 100 }).await?;
        for run in &listing.runs {
            let Some(temp_project) = run.temp_project.as_ref().filter(|temp| !temp.deleted) else { continue };
            // A run the engine held (cancelled above) deletes its own project as it ends, and its record is no longer written: it is the
            // engine's, not this loop's.
            if cancelled.contains(&run.id) || (engine.is_some() && is_run_active(run.status)) {
                continue;
            }
            let failed = |error: Error| {
                rt::console::error(&format!("Failed to delete the temporary project of workflow run {} {error:?}", run.id));
                false
            };
            let mut gone = false;
            if let Some(engine) = &engine {
                gone = engine.delete_temp_project(&run.id).await.unwrap_or_else(failed);
            }
            if let Some(projects) = deps.projects.as_ref().filter(|_| !gone && !is_run_active(run.status)) {
                gone = projects.delete_project(&temp_project.path).await.map(|()| true).unwrap_or_else(failed);
            }
            if !gone {
                keep.insert(run.id.clone());
            }
        }
        if listing.before.is_none() {
            break;
        }
        before = listing.before;
    }
    for run_id in &keep {
        let Some(mut run) = deps.run_store.load(run_id).await.ok().flatten() else { continue };
        if let Some(path) = run.temp_project.as_ref().filter(|temp| !temp.deleted).map(|temp| temp.path.clone()) {
            run.temp_project = Some(WorkflowRunTempProject { path, deleted: false, delete_after: Some(rt::date::now_iso()), ..Default::default() });
            _ = deps.run_store.save(&run).await;
        }
    }
    deps.run_store.delete_for_workflow(id, Some(&keep)).await?;
    deps.secrets.delete_for_workflow(id).await
}

fn send_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if let Some(error) = error.downcast_ref::<WorkflowError>() {
        return reply.code(error.status).send_json(&error.body());
    }
    // The engine's refusals carry their status, code, (INVALID_WORKFLOW) problems and (INVALID_INPUT) input errors.
    if let Some(error) = error.downcast_ref::<WorkflowEngineError>() {
        let status = if (400..600).contains(&error.status_code) { error.status_code } else { 500 };
        let body = WorkflowErrorDetail {
            code: error.code,
            message: error.message.clone(),
            problems: error.problems.clone(),
            op_index: None,
            input_errors: error.input_errors.clone(),
        };
        return reply.code(status).send_json(&WorkflowErrorBody { error: body });
    }
    reply.log().error_with(error, "workflow route failed");
    reply.code(500).send(serde_json::json!({ "error": { "code": "INTERNAL", "message": "The workflow request failed; see the daemon log." } }))
}

/// A body Fastify refuses before the handler runs (over the route's limit, of a media type with no parser, or not JSON). Fastify's own message
/// can quote the body, so it is never passed on.
fn send_body_error(reply: &Reply, error: &Error) -> Result<Payload> {
    let (status, code, message) = match error.prop("statusCode").and_then(json::num) {
        Some(413.0) => (413, "LIMIT_EXCEEDED", format!("The request body is larger than {} MiB.", WORKFLOW_WRITE_BODY_LIMIT / 1024 / 1024)),
        Some(415.0) => (415, "INVALID_REQUEST", "Send the request body as application/json.".to_owned()),
        Some(status) if (400.0..500.0).contains(&status) => (400, "INVALID_REQUEST", "The request body is not valid JSON.".to_owned()),
        _ => return send_error(reply, error),
    };
    reply.code(status).send(serde_json::json!({ "error": { "code": code, "message": message } }))
}

/// Who starts a run, from the request's principal: a chat, else the person.
fn started_by_of(principal: Option<CallerPrincipal>) -> WorkflowRunStartedBy {
    match principal {
        Some(CallerPrincipal::Agent(agent)) => WorkflowRunStartedBy::Thread { session_id: agent.thread_id },
        _ => WorkflowRunStartedBy::Human,
    }
}

/// A whole number of the query, within `min..=max`; one sent several times is not one.
fn int_query(request: &Request, name: &str, fallback: i64, min: i64, max: i64) -> Result<i64> {
    let query = request.query();
    let n = match query.value(name) {
        None => return Ok(fallback),
        Some(HeaderValue::One(text)) if text.is_empty() => return Ok(fallback),
        Some(HeaderValue::One(text)) => num::number(text),
        Some(HeaderValue::Many(_)) => f64::NAN,
    };
    if !num::is_integer(n) {
        return Err(invalid_request(format!("{name} must be an integer.")).into());
    }
    // Saturates, as the clamp to `max` does.
    Ok((n as i64).max(min).min(max))
}

/// A query value that is one non-empty string.
fn optional_query(request: &Request, name: &str) -> Option<String> {
    request.query_str(name).filter(|value| !value.is_empty())
}

/// A `1` / `true` switch of the query.
fn flag_query(request: &Request, name: &str) -> bool {
    matches!(request.query().get(name), Some("1" | "true"))
}

/// The request's body; `Null` without one.
fn body_of(request: &Request) -> Value {
    request.body_value().unwrap_or_default()
}

/// The body as an object, an absent or `null` one as `{}`.
fn object_body(request: &Request) -> Result<Map<String, Value>> {
    match body_of(request) {
        Value::Null => Ok(Map::new()),
        Value::Object(body) => Ok(body),
        _ => Err(invalid_request("The body must be a JSON object.").into()),
    }
}

/// A block's whole output: its file, else the inline preview (also when the file is gone or unreadable).
async fn stored_output(run_store: &FileRunStore, block: &PersistedBlockState) -> Option<Value> {
    if let Some(file) = &block.output_file
        && let Ok(output) = run_store.read_output_file(file).await
    {
        return Some(output);
    }
    block.output.clone()
}

type Deps = Rc<WorkflowRouteDeps>;

/// A handler whose failures are answered by [`send_error`].
fn guarded<F>(deps: &Deps, handler: impl Fn(Deps, Request, Reply) -> F + 'static) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>> + 'static
where
    F: Future<Output = Result<Payload>> + 'static,
{
    let deps = deps.clone();
    move |request, reply| {
        let answer = handler(deps.clone(), request, reply.clone());
        Box::pin(async move {
            match answer.await {
                Ok(payload) => Ok(payload),
                Err(error) => send_error(&reply, &error),
            }
        })
    }
}

/// Write routes: room for a 2 MiB definition, and a refused body answered in the workflow shape.
fn write_route() -> RouteOptions {
    RouteOptions::body_limit(WORKFLOW_WRITE_BODY_LIMIT).error_handler(|error, _request, reply| async move { send_body_error(&reply, &error) })
}

/// Registers every workflow route. Who calls is `request.get::<CallerPrincipal>("principal")`, stamped server-side (the user when absent).
pub fn register_workflow_routes(app: &Fastify, deps: WorkflowRouteDeps) {
    let deps = &Rc::new(deps);

    // Definitions
    app.get(workflow_routes::LIST, guarded(deps, list_workflows));
    app.post_with(workflow_routes::CREATE, write_route(), guarded(deps, create_workflow));
    app.post_with(workflow_routes::VALIDATE, write_route(), guarded(deps, validate));
    app.get(workflow_routes::BLOCK_TYPES, guarded(deps, |_, _, _| async { Ok(workflow_block_types()) }));
    app.get(workflow_routes::SCHEDULE_PREVIEW, guarded(deps, schedule_preview));
    app.post(workflow_routes::ACCOUNT_PREVIEW, guarded(deps, account_preview));
    app.get("/api/workflows/:id", guarded(deps, get_workflow));
    app.put_with("/api/workflows/:id", write_route(), guarded(deps, replace_workflow));
    app.delete("/api/workflows/:id", guarded(deps, delete_workflow));
    app.post_with("/api/workflows/:id/patch", write_route(), guarded(deps, patch_workflow));
    app.post("/api/workflows/:id/duplicate", guarded(deps, duplicate_workflow));

    // The reference index (read-only)
    app.get("/api/workflow-references/workflows/:id", guarded(deps, workflow_references));
    app.get("/api/workflow-references/prompts/:promptId", guarded(deps, prompt_references));
    app.get("/api/workflow-references/profiles/:profileId", guarded(deps, profile_references));

    // Expression preview (read-only)
    app.post_with("/api/workflows/:id/expression-preview", write_route(), guarded(deps, expression_preview));

    // Runs
    app.post_with("/api/workflows/:id/run", write_route(), guarded(deps, run_workflow));
    app.post("/api/workflows/:id/nodes/:nodeId/test", guarded(deps, test_node));
    app.get("/api/workflows/:id/runs", guarded(deps, list_runs));
    app.get("/api/workflow-runs/:runId", guarded(deps, get_run));
    app.get("/api/workflow-runs/:runId/nodes/:nodeId/output", guarded(deps, node_output));
    app.get("/api/workflow-runs/:runId/nodes/:nodeId/log", guarded(deps, node_log));
    app.post("/api/workflow-runs/:runId/cancel", guarded(deps, cancel_run));
    app.post("/api/workflow-runs/:runId/delete-temp-project", guarded(deps, delete_temp_project));

    // report_step_result
    app.post(workflow_routes::STEP_REPORT, guarded(deps, step_report));

    // Gates
    app.get(workflow_routes::GATES, guarded(deps, list_gates));
    app.post("/api/workflow-runs/:runId/gates/:gateId/decide", guarded(deps, decide_gate));

    // Secrets (names out, values in)
    app.get(workflow_routes::SECRETS, guarded(deps, list_secrets));
    app.put("/api/workflow-secrets/:name", guarded(deps, set_secret));
    app.delete("/api/workflow-secrets/:name", guarded(deps, delete_secret));
}

// Definitions

async fn list_workflows(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let mut workflows = deps.service.list();
    if let Some(project_path) = optional_query(&request, "projectPath") {
        let target = deps.project_target(&project_path)?;
        workflows.retain(|workflow| match &workflow.project {
            WorkflowProject::Existing { project_path, .. } => resolve(&[project_path]) == target.path,
            WorkflowProject::Temp { workspace, .. } => *workspace == target.workspace,
            WorkflowProject::Other(_) => false,
        });
    }
    let mut summaries = workflows.iter().map(|workflow| deps.summarize(workflow)).collect::<Result<Vec<_>>>()?;
    rt::sort::sort_by(&mut summaries, |a, b| str16::compare(&b.updated_at, &a.updated_at));
    Ok(Payload::json(&ListWorkflowsResponse { workflows: summaries }))
}

async fn create_workflow(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    deps.catalog_ready().await;
    let response = deps.service.create(&body_of(&request)).await?;
    reply.code(201).send_json(&response)
}

async fn validate(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let body = body_of(&request);
    let Some(candidate) = body.as_object().and_then(|body| body.get("workflow")) else {
        return Err(invalid_request("The body must be {workflow}.").into());
    };
    let id = json::get_str(candidate, &["id"]);
    deps.catalog_ready().await;
    let options = ValidateWorkflowOptions {
        catalog: deps.service.catalog(),
        secret_names: Some(deps.secrets.names(id)),
        saved_prompt_ids: Some((deps.saved_prompt_ids)()),
        session_profile_ids: deps.service.profile_ids(),
        known_workflow_ids: Some(deps.service.list().iter().map(|workflow| workflow.id.clone()).collect()),
        strict_schedule_intervals: Some(true),
    };
    Ok(Payload::json(&ValidateWorkflowResponse { problems: validate_workflow(candidate, &options).problems }))
}

async fn schedule_preview(_deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let cron = request.query_str("cron").unwrap_or_default();
    let tz = optional_query(&request, "tz").unwrap_or_else(|| "UTC".into());
    let count = int_query(&request, "count", SCHEDULE_PREVIEW_DEFAULT, 1, SCHEDULE_PREVIEW_MAX)?;
    let answer = match validate_cron(&cron, &tz) {
        Some(error) => SchedulePreviewResponse { valid: false, error: Some(error), next: Vec::new() },
        None => SchedulePreviewResponse { valid: true, error: None, next: next_runs(&cron, &tz, count, None) },
    };
    Ok(Payload::json(&answer))
}

async fn account_preview(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let body = body_of(&request);
    let Some(entries) = body.as_object().and_then(|body| body.get("chain")).and_then(Value::as_array) else {
        return Err(invalid_request("The body must be {chain, projectPath?}.").into());
    };
    let mut chain: Vec<AgentChainEntry> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match AGENT_CHAIN_ENTRY_SCHEMA.safe_parse_as(entry) {
            Ok(entry) => chain.push(entry),
            Err(error) => {
                let issue = error.issues.first();
                let place = issue.filter(|issue| !issue.path.is_empty()).map(|issue| format!(".{}", issue.path_join("."))).unwrap_or_default();
                let message = issue.map_or("is not an agent chain entry", |issue| issue.message.as_str());
                return Err(invalid_request(format!("chain[{index}]{place}: {message}")).into());
            }
        }
    }
    let project_path = json::non_empty(json::get_str(&body, &["projectPath"]));
    Ok(Payload::json(&AccountPreviewResponse { decision: engine.account_preview(chain, project_path).await? }))
}

async fn get_workflow(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let workflow = deps.service.require(request.param("id"))?;
    deps.catalog_ready().await;
    let problems = deps.service.problems(&workflow);
    Ok(Payload::json(&GetWorkflowResponse { workflow: Rc::unwrap_or_clone(workflow), problems }))
}

async fn replace_workflow(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    deps.catalog_ready().await;
    Ok(Payload::json(&deps.service.replace(request.param("id"), &body_of(&request)).await?))
}

async fn delete_workflow(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let revision = match query.value("revision") {
        None => None,
        Some(HeaderValue::One(text)) if text.is_empty() => None,
        Some(_) => Some(int_query(&request, "revision", 0, 0, MAX_SAFE_INTEGER)?),
    };
    // `?expectCallers=a,b` (empty: none): the callers an approval card showed (409 CALLERS_CHANGED).
    let expect_callers: Option<Vec<String>> = match query.value("expectCallers") {
        None => None,
        Some(HeaderValue::One(text)) => Some(text.split(',').filter(|id| !id.is_empty()).map(str::to_owned).collect()),
        Some(HeaderValue::Many(_)) => return Err(invalid_request("expectCallers must be a comma-separated list of workflow ids.").into()),
    };
    delete_workflow_cascade(&deps, request.param("id"), revision, expect_callers.as_deref()).await?;
    reply.code(204).send(())
}

async fn patch_workflow(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    deps.catalog_ready().await;
    Ok(Payload::json(&deps.service.patch(request.param("id"), &body_of(&request)).await?))
}

async fn duplicate_workflow(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    deps.catalog_ready().await;
    let response = deps.service.duplicate(request.param("id")).await?;
    reply.code(201).send_json(&response)
}

// The reference index (read-only)

async fn workflow_references(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let answer = deps.service.references.callers(id);
    Ok(Payload::json(&WorkflowReferencesResponse {
        version: answer.version,
        workflow_id: id.to_owned(),
        calls: deps.service.references.calls(id),
        callers: answer.callers.map(|callers| callers.into_iter().map(|entry| deps.named(entry)).collect()),
        unknown_reason: answer.unknown_reason.filter(|reason| !reason.is_empty()),
    }))
}

async fn prompt_references(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let prompt_id = request.param("promptId");
    let answer = deps.service.references.prompt_uses(prompt_id);
    Ok(Payload::json(&PromptReferencesResponse {
        version: answer.version,
        prompt_id: prompt_id.to_owned(),
        workflows: answer.workflows.into_iter().map(|entry| deps.named_use(entry)).collect(),
        unknown_reason: answer.unknown_reason.filter(|reason| !reason.is_empty()),
    }))
}

async fn profile_references(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let profile_id = request.param("profileId");
    let answer = deps.service.references.profile_uses(profile_id);
    Ok(Payload::json(&ProfileReferencesResponse {
        version: answer.version,
        profile_id: profile_id.to_owned(),
        workflows: answer.workflows.into_iter().map(|entry| deps.named_use(entry)).collect(),
        unknown_reason: answer.unknown_reason.filter(|reason| !reason.is_empty()),
    }))
}

// Expression preview (read-only)

/// A run with a reader of its blocks' whole outputs: the engine's while attached, else the run store's. The caller sets `how`.
async fn load_preview_run(deps: &WorkflowRouteDeps, run_id: &str) -> Result<Option<ExpressionPreviewRun>> {
    let how = WorkflowExpressionPreviewRunSource::Latest;
    if let Some(engine) = (deps.engine)() {
        let Some(run) = engine.get_run(run_id).await? else { return Ok(None) };
        let run_id = run_id.to_owned();
        let output = move |node_id: &str| -> LocalBoxFuture<'static, Result<Option<Value>>> {
            let (engine, run_id, node_id) = (engine.clone(), run_id.clone(), node_id.to_owned());
            Box::pin(async move { Ok(engine.node_output(&run_id, &node_id).await?.output) })
        };
        return Ok(Some(ExpressionPreviewRun { run: Rc::new(run), how, note: None, output: Rc::new(output) }));
    }
    let Some(persisted) = deps.run_store.load(run_id).await? else { return Ok(None) };
    let (run, persisted, run_store) = (Rc::new(persisted_run_to_wire(&persisted)), Rc::new(persisted), deps.run_store.clone());
    let output = move |node_id: &str| -> LocalBoxFuture<'static, Result<Option<Value>>> {
        let (persisted, run_store, node_id) = (persisted.clone(), run_store.clone(), node_id.to_owned());
        Box::pin(async move {
            let Some(block) = persisted.blocks.get(&node_id) else { return Ok(None) };
            Ok(stored_output(&run_store, block).await)
        })
    };
    Ok(Some(ExpressionPreviewRun { run, how, note: None, output: Rc::new(output) }))
}

/// The requested run, else the latest that reached `node`, else the latest (a skipped fire holds nothing).
async fn preview_source(
    deps: &WorkflowRouteDeps,
    workflow: &Workflow,
    node: Option<&WorkflowNode>,
    run_id: Option<&str>,
) -> Result<Option<ExpressionPreviewRun>> {
    if let Some(run_id) = run_id {
        let Some(loaded) = load_preview_run(deps, run_id).await? else { return Err(run_not_found(run_id).into()) };
        if loaded.run.workflow_id != workflow.id {
            let message = format!("Run {} is not a run of this workflow.", str16::excerpt(run_id, 120));
            return Err(WorkflowError::new(404, WorkflowErrorCode::RunNotFound, message).into());
        }
        return Ok(Some(ExpressionPreviewRun { how: WorkflowExpressionPreviewRunSource::Requested, ..loaded }));
    }
    let opts = ListRunsOptions { before: None, limit: PREVIEW_RUN_SEARCH };
    let listing = match (deps.engine)() {
        Some(engine) => engine.list_runs(&workflow.id, opts).await?,
        None => deps.run_store.list_for_workflow(&workflow.id, opts).await?,
    };
    // The fallback: the newest run with a finished block (a queued run holds no data yet), else the newest.
    let mut newest: Option<ExpressionPreviewRun> = None;
    let mut with_data: Option<ExpressionPreviewRun> = None;
    for summary in &listing.runs {
        if summary.status == WorkflowRunStatus::Skipped {
            continue;
        }
        let Some(loaded) = load_preview_run(deps, &summary.id).await.ok().flatten() else { continue };
        newest.get_or_insert_with(|| loaded.clone());
        let has_data = loaded.run.blocks.values().any(|block| is_finished_block_status(block.status));
        if has_data {
            with_data.get_or_insert_with(|| loaded.clone());
        }
        let Some(node) = node else {
            if has_data {
                break;
            }
            continue;
        };
        let reached = |status| !matches!(status, WorkflowBlockStatus::Pending | WorkflowBlockStatus::Queued | WorkflowBlockStatus::Skipped);
        if loaded.run.blocks.get(&node.id).is_some_and(|block| reached(block.status)) {
            return Ok(Some(ExpressionPreviewRun { how: WorkflowExpressionPreviewRunSource::ReachedNode, ..loaded }));
        }
    }
    let Some(chosen) = with_data.or_else(|| newest.clone()) else { return Ok(None) };
    let note = newest.filter(|newest| !Rc::ptr_eq(&newest.run, &chosen.run)).map(|newest| {
        format!("The newest run ({}, {}) has no finished block yet: run {} was used.", newest.run.id, newest.run.status, chosen.run.id)
    });
    Ok(Some(ExpressionPreviewRun { how: WorkflowExpressionPreviewRunSource::Latest, note, ..chosen }))
}

async fn expression_preview(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let parsed = parse_expression_preview_request(&body_of(&request)).map_err(invalid_request)?;
    let workflow = deps.service.require(request.param("id"))?;
    let node = match &parsed.node {
        None => None,
        Some(wanted) => {
            let by_id = workflow.nodes.iter().find(|candidate| candidate.id == *wanted);
            let Some(node) = by_id.or_else(|| workflow.nodes.iter().find(|candidate| candidate.name == *wanted)) else {
                let message = format!("The workflow has no block with id or name {}.", str16::excerpt(wanted, 120));
                return Err(WorkflowError::new(404, WorkflowErrorCode::NodeNotFound, message).into());
            };
            Some(node)
        }
    };
    let source = preview_source(&deps, &workflow, node, parsed.run_id.as_deref()).await?;
    let secrets = deps.secrets.resolve(&workflow.id);
    let input =
        ExpressionPreviewInput { workflow: &workflow, request: &parsed, node, source: source.as_ref(), secrets: &secrets, now: Date::now() };
    Ok(Payload::json(&preview_expressions(input).await?))
}

// Runs

/// The body's request as the engine takes it. Nothing has checked its types: a switch is on only when it is `true`, and an id that is not a
/// text names nothing.
fn run_request_of(body: &Map<String, Value>) -> Result<RunWorkflowRequest> {
    let expected_revision = match body.get("expectedRevision") {
        None => None,
        Some(value) => match value.as_f64().filter(|n| num::is_integer(*n) && *n >= 0.0) {
            Some(revision) => Some(revision as i64),
            None => {
                let message = "expectedRevision must be a non-negative integer.";
                return Err(WorkflowEngineError::new(400, WorkflowErrorCode::InvalidRequest, message).into());
            }
        },
    };
    let flag = |key: &str| body.get(key).map(|value| *value == Value::Bool(true));
    let id = |key: &str| body.get(key).map(json::string);
    Ok(RunWorkflowRequest {
        input: body.get("input").cloned(),
        test: flag("test"),
        from_node_id: id("fromNodeId"),
        retry_of: id("retryOf"),
        use_pinned: flag("usePinned"),
        force: flag("force"),
        expected_revision,
    })
}

async fn run_workflow(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let id = request.param("id");
    deps.service.require(id)?;
    let body = object_body(&request)?;
    // Who started the run is the daemon's word: the request's principal, an in-chat agent's minted in-process, never a
    // field a client can send (one is dropped).
    let caller = RunCaller { started_by: Some(started_by_of(request.get("principal"))) };
    Ok(Payload::json(&engine.run(id, run_request_of(&body)?, caller).await?))
}

async fn test_node(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let workflow = deps.service.require(request.param("id"))?;
    let node_id = request.param("nodeId");
    if !workflow.nodes.iter().any(|node| node.id == node_id) {
        return Err(node_not_found(node_id).into());
    }
    Ok(Payload::json(&engine.test_node(&workflow.id, node_id).await?))
}

async fn list_runs(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    deps.service.require(id)?;
    let limit = int_query(&request, "limit", RUNS_PAGE_DEFAULT, 1, RUNS_PAGE_MAX)?;
    let opts = ListRunsOptions { before: optional_query(&request, "before"), limit };
    let listing = match (deps.engine)() {
        Some(engine) => engine.list_runs(id, opts).await?,
        None => deps.run_store.list_for_workflow(id, opts).await?,
    };
    Ok(Payload::json(&listing))
}

async fn get_run(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let run_id = request.param("runId");
    let run = match (deps.engine)() {
        Some(engine) => engine.get_run(run_id).await?,
        None => deps.run_store.load(run_id).await?.map(|run| persisted_run_to_wire(&run)),
    };
    let Some(run) = run else { return Err(run_not_found(run_id).into()) };
    Ok(Payload::json(&GetWorkflowRunResponse { run }))
}

async fn node_output(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let (run_id, node_id) = (request.param("runId"), request.param("nodeId"));
    let answer = |output: Option<Value>| Ok(Payload::json(&GetWorkflowNodeOutputResponse { output: output.unwrap_or_default() }));
    if let Some(engine) = (deps.engine)() {
        deps.require_run_summary(run_id).await?;
        let found = engine.node_output(run_id, node_id).await?;
        if !found.found {
            return Err(node_not_found(node_id).into());
        }
        return answer(found.output);
    }
    let Some(run) = deps.run_store.load(run_id).await? else { return Err(run_not_found(run_id).into()) };
    let Some(block) = run.blocks.get(node_id) else { return Err(node_not_found(node_id).into()) };
    answer(stored_output(&deps.run_store, block).await)
}

async fn node_log(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    let (run_id, node_id) = (request.param("runId"), request.param("nodeId"));
    let query = request.query();
    let stream = match query.value("stream") {
        None => LogStream::Stdout,
        Some(value) => {
            value.as_str().and_then(LogStream::from_name).ok_or_else(|| invalid_request("stream must be stdout or stderr."))?
        }
    };
    let offset = int_query(&request, "offset", 0, 0, MAX_SAFE_INTEGER)?;
    let max_bytes = int_query(&request, "maxBytes", LOG_WINDOW_DEFAULT, 1, LOG_WINDOW_MAX)?;
    let follow = flag_query(&request, "follow");
    let summary = deps.require_run_summary(run_id).await?;

    let path = match (deps.engine)() {
        Some(engine) => engine.node_log_path(run_id, node_id, stream).await?,
        None => {
            let Some(run) = deps.run_store.load(run_id).await? else { return Err(run_not_found(run_id).into()) };
            let Some(block) = run.blocks.get(node_id) else { return Err(node_not_found(node_id).into()) };
            if block.attempt >= 1 {
                Some(join(&[&deps.run_store.attempt_path(run_id, node_id, storage_attempt(block, None))?, &format!("{stream}.log")]))
            } else {
                None
            }
        }
    };
    let is_live: Rc<dyn Fn() -> bool> = {
        let (deps, run_id, node_id) = (deps.clone(), run_id.to_owned(), node_id.to_owned());
        Rc::new(move || (deps.engine)().is_some_and(|engine| engine.is_node_log_live(&run_id, &node_id)))
    };
    let redactor = create_redactor(&deps.log_secrets_of(summary).await?);

    if !follow {
        let window = match &path {
            None => LogWindow { text: String::new(), next_offset: offset, eof: true, size: 0 },
            Some(path) => {
                read_log_window(path, offset, Some(max_bytes), Some(&redactor), ReadLogWindowOptions { hold_tail: is_live() }).await?
            }
        };
        // The MCP tools' in-process client sees no headers.
        if query.value("format").and_then(|value| value.as_str()) == Some("json") {
            return reply.send(serde_json::json!({ "text": window.text, "nextOffset": window.next_offset, "eof": window.eof, "size": window.size }));
        }
        let bit = |on: bool| if on { "1" } else { "0" };
        return reply
            .header("x-log-next-offset", window.next_offset.to_string())
            .header("x-log-eof", bit(window.eof))
            .header("x-log-size", window.size.to_string())
            .header("x-log-live", bit(is_live()))
            .type_("text/plain; charset=utf-8")
            .send(window.text);
    }

    // Follow: the client may hang up before anything is registered.
    reply.hijack();
    if request.raw().destroyed() {
        return Ok(Payload::Undefined);
    }
    let raw = reply.raw();
    raw.write_head(200, [("content-type", "text/plain; charset=utf-8"), ("cache-control", "no-cache"), ("x-accel-buffering", "no")])?;
    let abort = Rc::new(AbortController::new());
    let signal = abort.signal();
    let on_close = move || abort.abort();
    let closes = [request.raw().on_close(on_close.clone()), raw.on_close(on_close)];
    if let Some(path) = &path {
        let options = FollowLogOptions { offset: Some(offset), is_live, signal: Some(signal.clone()), redactor: Some(redactor) };
        let mut chunks = follow_log(path, options);
        while let Some(chunk) = chunks.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    request.log().warn_with(&error, "workflow log follow ended with an error");
                    break;
                }
            };
            if signal.aborted() {
                break;
            }
            if !raw.write(chunk) {
                let drained = Rc::new(Deferred::<()>::new());
                let done = drained.clone();
                let drain = raw.once_drain(move || _ = done.resolve(()));
                let done = drained.clone();
                let aborted = signal.on_abort(move |_| _ = done.resolve(()));
                drained.promise().await;
                drain.off();
                signal.off(aborted);
            }
        }
    }
    for close in &closes {
        close.off();
    }
    if !raw.writable_ended() {
        raw.end();
    }
    Ok(Payload::Reply)
}

async fn cancel_run(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let run_id = request.param("runId");
    deps.require_run_summary(run_id).await?;
    if !engine.cancel(run_id).await? {
        return Err(WorkflowError::new(409, WorkflowErrorCode::RunNotActive, "The run is not running.").into());
    }
    Ok(serde_json::json!({ "cancelled": true }).into())
}

async fn delete_temp_project(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let run_id = request.param("runId");
    deps.require_run_summary(run_id).await?;
    Ok(serde_json::json!({ "deleted": engine.delete_temp_project(run_id).await? }).into())
}

// report_step_result

/// The calling chat is the request's agent principal (minted in-process by the catalog executor for an in-chat tool call), never a body
/// field: any other caller (the GUI, a REST client, an external MCP client) is not a workflow step and is refused the same way.
async fn step_report(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let thread_id = match request.get::<CallerPrincipal>("principal") {
        Some(CallerPrincipal::Agent(agent)) if !agent.thread_id.is_empty() => agent.thread_id,
        _ => {
            let message = "This chat is not a workflow step that reports a result.";
            return Err(WorkflowError::new(403, WorkflowErrorCode::NotAWorkflowStep, message).into());
        }
    };
    let engine = deps.require_engine()?;
    let body = body_of(&request);
    if !body.is_object() {
        return Err(invalid_request("The body must be {outcome?, summary, outputs?}.").into());
    }
    Ok(Payload::json(&engine.report_step_result(&thread_id, StepReportArgs::from(&body)).await?))
}

// Gates

async fn list_gates(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let include_decided = flag_query(&request, "includeDecided");
    let project_path = match optional_query(&request, "projectPath") {
        Some(raw) => Some(deps.project_target(&raw)?.path),
        None => None,
    };
    if let Some(engine) = (deps.engine)() {
        let query = ListWorkflowGatesQuery { project_path, include_decided: include_decided.then_some(true) };
        return Ok(Payload::json(&engine.list_gates(query).await?));
    }
    // No engine yet (boot): the waiting gates the unfinished runs on disk recorded.
    let mut gates: Vec<WorkflowGateState> = Vec::new();
    for run in deps.run_store.list_unfinished().await? {
        let in_project = project_path.as_ref().is_none_or(|wanted| run.project_path.as_ref().is_some_and(|path| resolve(&[path]) == *wanted));
        if !in_project {
            continue;
        }
        for gate in run.gates.iter().flat_map(|gates| gates.values()).filter(|gate| include_decided || is_gate_waiting(gate)) {
            gates.push(WorkflowGateState {
                workflow_name: Some(run.workflow_name.clone()),
                project_path: run.project_path.clone().or_else(|| gate.project_path.clone()),
                ..gate.clone()
            });
        }
    }
    rt::sort::sort_by(&mut gates, |x, y| str16::compare(&x.opened_at, &y.opened_at));
    Ok(Payload::json(&ListWorkflowGatesResponse { gates }))
}

async fn decide_gate(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let engine = deps.require_engine()?;
    let body = object_body(&request)?;
    let (choice, comment, escalate) = (body.get("choice"), body.get("comment"), body.get("escalate"));
    if choice.is_some_and(|choice| !choice.is_string()) {
        return Err(invalid_request("choice must be a string.").into());
    }
    if comment.is_some_and(|comment| !comment.is_null() && !comment.is_string()) {
        return Err(invalid_request("comment must be a string.").into());
    }
    if escalate.is_some_and(|escalate| !escalate.is_boolean()) {
        return Err(invalid_request("escalate must be a boolean.").into());
    }
    let escalate = escalate == Some(&Value::Bool(true));
    if !escalate && choice.is_none() {
        return Err(invalid_request("Pass choice (one of the gate's choice ids), or escalate (agent deciders).").into());
    }
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    let decide = DecideWorkflowGateRequest { choice: text(choice), comment: text(comment), escalate: escalate.then_some(true) };
    // Who decides is the principal (the daemon's), checked against the gate's record.
    let principal = request.get::<CallerPrincipal>("principal").unwrap_or_default();
    match engine.decide_gate(request.param("runId"), request.param("gateId"), decide, &principal).await {
        Ok(answer) => Ok(Payload::json(&answer)),
        Err(error) => match error.downcast_ref::<GateRefusal>() {
            Some(refusal) if refusal.code == WorkflowErrorCode::EngineUnavailable => Err(engine_unavailable().into()),
            Some(refusal) => Err(WorkflowError::new(refusal.status_code, refusal.code, refusal.message.clone()).into()),
            None => Err(error),
        },
    }
}

// Secrets (names out, values in)

async fn list_secrets(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let workflow_id = deps.secret_scope(&request)?;
    Ok(Payload::json(&ListWorkflowSecretsResponse { secrets: deps.secrets.list(workflow_id.as_deref()) }))
}

async fn set_secret(deps: Deps, request: Request, _reply: Reply) -> Result<Payload> {
    let workflow_id = deps.secret_scope(&request)?;
    let body = body_of(&request);
    let Some(value) = json::get_str(&body, &["value"]) else {
        return Err(WorkflowError::new(400, WorkflowErrorCode::SecretInvalid, "The body must be {value} with a string value.").into());
    };
    deps.secrets.set(request.param("name"), value, workflow_id.as_deref()).await?;
    Ok(Payload::json(&ListWorkflowSecretsResponse { secrets: deps.secrets.list(workflow_id.as_deref()) }))
}

async fn delete_secret(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    // The same checks as PUT: a name a secret can have, a workflow that exists.
    let workflow_id = deps.secret_scope(&request)?;
    let name = request.param("name");
    if !WORKFLOW_SECRET_NAME_PATTERN.test(name) {
        let message = "Not a valid secret name: an uppercase letter, then uppercase letters, digits or _ (at most 64).";
        return Err(WorkflowError::new(400, WorkflowErrorCode::SecretInvalid, message).into());
    }
    deps.secrets.delete(name, workflow_id.as_deref()).await?;
    reply.code(204).send(())
}
