//! Port of apps/daemon/src/mcp/tools/workflow-preview.ts
//!
//! Workflows family: the pure half the workflow tools (`workflows.rs`) and the
//! saved-prompt tools share, reaching the daemon through `DaemonApi` only (the catalog's import-graph rule):
//!
//! - the workflow route helpers (errors, problems, reads);
//! - a workflow's project UNION: its project (an existing one, or a temporary one in a workspace), every block's
//!   `project_override`, a `set_project` op's project, and, recursively, every sub-workflow a `workflow` block runs;
//! - the Admin cards' COMPLETE previews: triggers, every block with code/shell sources, HTTP requests and agent prompts in full
//!   (a saved prompt's current body in full, labelled with its title), the union with each workspace's git identity, validation
//!   problems, and for an edit the ops and a graph diff;
//! - the pins those previews freeze (the workflow revision, each shown prompt's SHA-256) and their re-verification
//!   (`PREVIEW_STALE`);
//! - which workflows reference a saved prompt ([`workflows_referencing_prompt`]);
//! - the workflows that run one as a sub-workflow ([`workflow_callers`]).
//!
//! The last two read the daemon's reference index (`workflow_routes.workflow_references` / `prompt_references`), which the workflow
//! store keeps in step with every save; an answer the index cannot give (a definition this build cannot read) is `None` here, and
//! callers fail closed.
use super::is_full_access;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ApprovalPreviewChange, ApprovalPreviewChangeKind, ApprovalPreviewFieldRow, ApprovalPreviewSection,
    GetWorkflowResponse, GitRepoRef, GraphLike, NodeConfigView, NodeLike, TriggerSummaryOptions, WORKFLOW_LIMITS, Workflow, WorkflowEdge,
    WorkflowInputDecl, WorkflowInputError, WorkflowInputType, WorkflowLoopSessionMode, WorkflowMembers, WorkflowNode, WorkflowNodeConfig,
    WorkflowNodeType, WorkflowProblem, WorkflowProblemSeverity, WorkflowProject, downstream_of, is_trigger_type, members_of,
    reachable_from_triggers, trigger_summary_text, upstream_of, workflow_routes,
};
use orq_config_3::config_pkg::{NO_LOOP_LIMIT, TriggerGitConfig, WorkflowProjectSource};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error, expect_ok};
use orq_mcp_1::mcp::result::clip_text;
use orq_mcp_2::mcp::addressing::{canonical_project, project_names_for};
use orq_mcp_catalog_1::mcp::catalog::approval_card::{caution, code, diff, fields, flagged_row, row, titled_text};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, CallApprovalOutcome, PendingProject, ScopeClaim, ToolCaller};
use rt::uri::encode_uri_component;
use rt::{Regex, Result, crypto, json, num, re, sort, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

// Route helpers

/// What follows an error's message, by code.
fn error_hint(code: &str) -> &'static str {
    match code {
        "WORKFLOW_NOT_FOUND" => " list_workflows shows the workflows and their ids.",
        "RUN_NOT_FOUND" => " get_workflow_runs {workflowId} lists a workflow's runs.",
        "NODE_NOT_FOUND" => " get_workflow lists the blocks' ids and names.",
        "REVISION_CONFLICT" => {
            " The workflow changed since you read it: re-read it with get_workflow (its current revision), then send your ops again."
        }
        "INVALID_WORKFLOW" => " Fix the problems listed; list_workflow_block_types shows each block's config.",
        "RUN_NOT_ACTIVE" => " The run already ended: get_workflow_runs {runId} shows how.",
        "SECRET_INVALID" => " A secret name is A-Z, 0-9 and _, starting with a letter; a value is at most 64 KiB.",
        "INVALID_REPORT" => " Fix what is listed and call report_step_result again.",
        "INVALID_INPUT" => {
            " Fix every input listed and call again: get_workflow shows the declared inputs (name, type, required, values, default)."
        }
        "GATE_NOT_FOUND" => " list_workflow_gates lists the waiting gates with their runId and gateId.",
        "GATE_NOT_DECIDER" => " Do not retry: the person (or the assigned agent) decides this gate.",
        _ => "",
    }
}

/// At most this many input errors in an error's detail (a workflow declares at most 30 inputs).
const MAX_INPUT_ERRORS: usize = 50;

/// Input errors from a daemon body, kept only when they have the shape. `None`: TS's `undefined`.
pub fn sanitize_input_errors(raw: Option<&Value>) -> Vec<WorkflowInputError> {
    let Some(Value::Array(entries)) = raw else { return vec![] };
    let valid = entries.iter().filter_map(|entry| {
        let message = clip_text(json::get_str(entry, &["message"])?, 400);
        Some(WorkflowInputError { input: json::get_str(entry, &["input"]).map(|input| clip_text(input, 60)), message })
    });
    valid.take(MAX_INPUT_ERRORS).collect()
}

/// INVALID_INPUT before anything starts (a run's card): every problem in the text and in `detail.inputErrors`.
pub fn invalid_input_error(errors: &[WorkflowInputError]) -> ToolError {
    let shown: Vec<&str> = errors.iter().take(10).map(|error| error.message.as_str()).collect();
    let more = if errors.len() > shown.len() { format!("; … ({} more in detail.inputErrors)", errors.len() - shown.len()) } else { String::new() };
    let message = format!("The input does not fit the workflow's inputs: {}{more}.{}", shown.join("; "), error_hint("INVALID_INPUT"));
    let mut detail = Map::new();
    detail.insert("inputErrors".into(), json::to_value(&errors[..errors.len().min(MAX_INPUT_ERRORS)]));
    ToolError::with_detail("INVALID_INPUT", message, detail)
}

/// Declared inputs as an agent reads them (`get_workflow`, `list_workflows`): what to pass, compactly.
pub fn inputs_view(inputs: &[WorkflowInputDecl]) -> Vec<Map<String, Value>> {
    let view = |decl: &WorkflowInputDecl| {
        let mut view = Map::new();
        view.insert("name".into(), decl.name.as_str().into());
        view.insert("type".into(), decl.r#type.as_str().into());
        view.insert("required".into(), (decl.required == Some(true)).into());
        if decl.r#type == WorkflowInputType::Enum {
            view.insert("values".into(), decl.values.clone().unwrap_or_default().into());
        }
        if let Some(default) = &decl.default {
            view.insert("default".into(), default.clone());
        }
        if let Some(description) = json::non_empty(decl.description.as_deref()) {
            view.insert("description".into(), clip_text(description, WORKFLOW_LIMITS.input_description_chars as i64).into());
        }
        if decl.multiline == Some(true) && decl.r#type == WorkflowInputType::String {
            view.insert("multiline".into(), true.into());
        }
        view
    };
    inputs.iter().map(view).collect()
}

/// Problems listed in a result / an error's detail, and quoted in an error's text.
const MAX_PROBLEMS: usize = 100;
const MAX_PROBLEMS_IN_MESSAGE: usize = 8;

/// Problems from a daemon body, kept only when they have the shape (a route from another build may send anything). `None`: TS's
/// `undefined`.
pub fn sanitize_problems(raw: Option<&Value>) -> Vec<WorkflowProblem> {
    let Some(Value::Array(entries)) = raw else { return vec![] };
    let problem = |entry: &Value| {
        let text = |key: &str| json::get_str(entry, &[key]).map(str::to_owned);
        Some(WorkflowProblem {
            severity: match json::get_str(entry, &["severity"]) {
                Some("warning") => WorkflowProblemSeverity::Warning,
                Some("info") => WorkflowProblemSeverity::Info,
                _ => WorkflowProblemSeverity::Error,
            },
            code: text("code")?,
            message: clip_text(&text("message")?, 500),
            node_id: text("nodeId"),
            edge_id: text("edgeId"),
            field: text("field").map(|field| clip_text(&field, 200)),
        })
    };
    entries.iter().filter_map(problem).collect()
}

/// One problem as an error's text or a card says it.
pub fn problem_line(problem: &WorkflowProblem) -> String {
    let field = json::non_empty(problem.field.as_deref()).map(|field| format!(" ({field})")).unwrap_or_default();
    clip_text(&format!("{} {}{field}: {}", problem.severity, problem.code, problem.message), 300)
}

/// Errors first, then warnings, then infos: the order a reader fixes them in.
pub fn sorted_problems(problems: &[WorkflowProblem]) -> Vec<WorkflowProblem> {
    let mut sorted = problems.to_vec();
    sorted.sort_by_key(|problem| match problem.severity {
        WorkflowProblemSeverity::Error => 0,
        WorkflowProblemSeverity::Warning => 1,
        WorkflowProblemSeverity::Info => 2,
    });
    sorted
}

/// What [`problems_view`] answers; its keys are spread into a result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemsView {
    pub problems: Vec<WorkflowProblem>,
    pub error_count: usize,
    pub warning_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problems_omitted: Option<usize>,
}

/// A result's problems: sorted, at most 100, with counts.
pub fn problems_view(problems: &[WorkflowProblem]) -> ProblemsView {
    let mut sorted = sorted_problems(problems);
    let count = |severity| sorted.iter().filter(|problem| problem.severity == severity).count();
    let (error_count, warning_count) = (count(WorkflowProblemSeverity::Error), count(WorkflowProblemSeverity::Warning));
    let problems_omitted = (sorted.len() > MAX_PROBLEMS).then(|| sorted.len() - MAX_PROBLEMS);
    sorted.truncate(MAX_PROBLEMS);
    ProblemsView { problems: sorted, error_count, warning_count, problems_omitted }
}

/// The op a refused patch failed on.
fn op_index_of(env: &Map<String, Value>) -> Option<i64> {
    [Some(env), json::record(env.get("detail")), json::record(env.get("details"))]
        .into_iter()
        .flatten()
        .find_map(|holder| holder.get("opIndex").and_then(json::int).filter(|index| *index >= 0))
}

/// A failed workflow route as a [`ToolError`]. The workflow envelope `{error: {code, message, problems?}}` passes its code through; its
/// problems go into the text (the part every client shows) and, whole, into `detail.problems`. Anything else falls back to the MCP's
/// generic mapping (`daemon_error`), which never echoes a 5xx body.
pub fn workflow_error(res: &DaemonResponse) -> ToolError {
    let Some((env, code)) = json::get_object(&res.body, &["error"]).and_then(|env| Some((env, env.get("code")?.as_str()?))) else {
        return daemon_error(res, None);
    };
    let problems = sorted_problems(&sanitize_problems(env.get("problems")));
    let said = env.get("message").and_then(Value::as_str).map(str16::trim);
    let mut message = json::non_empty(said).unwrap_or(code).to_owned();
    if !message.ends_with(['.', '!', '?']) {
        message.push('.');
    }
    message.push_str(error_hint(code));
    if !problems.is_empty() {
        let shown: Vec<String> = problems.iter().take(MAX_PROBLEMS_IN_MESSAGE).map(problem_line).collect();
        let more = if problems.len() > shown.len() { format!("; … ({} more in detail.problems)", problems.len() - shown.len()) } else { String::new() };
        message.push_str(&format!(" Problems: {}{more}.", shown.join("; ")));
    }
    let mut detail = Map::new();
    if !problems.is_empty() {
        json::spread(&mut detail, &json::to_value(&problems_view(&problems)));
    }
    let input_errors = sanitize_input_errors(env.get("inputErrors"));
    if !input_errors.is_empty() {
        // The message first, as `sanitizeInputErrors` writes each.
        let row = |error: WorkflowInputError| {
            let mut row = Map::from_iter([("message".to_owned(), Value::from(error.message))]);
            row.extend(error.input.map(|input| ("input".to_owned(), input.into())));
            Value::Object(row)
        };
        detail.insert("inputErrors".into(), input_errors.into_iter().map(row).collect());
    }
    if let Some(op_index) = op_index_of(env) {
        detail.insert("opIndex".into(), op_index.into());
    }
    ToolError { code: code.to_owned(), message, detail: (!detail.is_empty()).then_some(Value::Object(detail)) }
}

/// The body of a successful workflow response, or [`workflow_error`]. TS only casts the body: with `T = Value` a success never fails.
pub fn expect_workflow_ok<T: DeserializeOwned>(res: DaemonResponse) -> Result<T> {
    if res.status >= 400 {
        return Err(workflow_error(&res).into());
    }
    json::from_value(res.body)
}

/// `api.request("GET", path)`.
async fn get(api: &dyn DaemonApi, path: &str) -> Result<DaemonResponse> {
    api.request(DaemonMethod::Get, path, DaemonRequestOptions::default()).await
}

/// One workflow's definition and problems (WORKFLOW_NOT_FOUND passes through).
pub async fn read_workflow(api: &dyn DaemonApi, workflow_id: &str) -> Result<GetWorkflowResponse> {
    let mut body: Value = expect_workflow_ok(get(api, &workflow_routes::workflow(workflow_id)).await?)?;
    let workflow = json::from_value(body.get_mut("workflow").map(Value::take).unwrap_or_default())?;
    Ok(GetWorkflowResponse { workflow, problems: sanitize_problems(body.get("problems")) })
}

/// Validation problems of a definition the daemon has not saved (the validate route).
pub async fn validate_definition(api: &dyn DaemonApi, workflow: &(impl Serialize + ?Sized)) -> Result<Vec<WorkflowProblem>> {
    let body = Map::from_iter([("workflow".to_owned(), json::to_value(workflow))]);
    let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
    let answer: Value = expect_workflow_ok(api.request(DaemonMethod::Post, workflow_routes::VALIDATE, opts).await?)?;
    Ok(sanitize_problems(answer.get("problems")))
}

// Labels

/// "ws/project" of a project path, or the path itself when it names none.
fn project_label(path: &str, workspaces_dir: &str) -> String {
    let names = project_names_for(path, workspaces_dir);
    match (json::non_empty(names.workspace.as_deref()), json::non_empty(names.name.as_deref())) {
        (Some(workspace), Some(name)) => format!("{workspace}/{name}"),
        _ => path.to_owned(),
    }
}

/// "ws/name" of a canonical project path under the (canonical) workspaces root, else the path.
fn canonical_label(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match parts[..] {
        [.., workspace, name] => format!("{workspace}/{name}"),
        _ => path.to_owned(),
    }
}

/// "ws/project" for an existing project, words for a temp one.
pub fn workflow_project_label(project: &WorkflowProject, workspaces_dir: &str) -> String {
    match project {
        WorkflowProject::Existing { project_path, .. } => project_label(project_path, workspaces_dir),
        WorkflowProject::Temp { workspace, source, .. } => {
            let source = match source {
                WorkflowProjectSource::Clone { url, r#ref, .. } => {
                    let at = json::non_empty(r#ref.as_deref()).map(|r#ref| format!(" at {ref}")).unwrap_or_default();
                    format!("a clone of {url}{at}")
                }
                WorkflowProjectSource::Empty { .. } | WorkflowProjectSource::Other(_) => "empty".to_owned(),
            };
            format!("temporary project in workspace {workspace} ({source})")
        }
        // Every kind but `existing` reads as a temporary project.
        WorkflowProject::Other(project) => {
            let read = |key: &str| project.get(key).cloned().unwrap_or_default();
            let workspace = read("workspace").as_str().unwrap_or("undefined").to_owned();
            let source = json::from_value(read("source")).unwrap_or(WorkflowProjectSource::Other(Value::Null));
            workflow_project_label(&WorkflowProject::Temp { workspace, source, extra: Map::new() }, workspaces_dir)
        }
    }
}

// The project union

/// A sub-workflow of a [`WorkflowUnion`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUnionChild {
    pub workflow_id: String,
    /// `None` = not found.
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<WorkflowProject>,
}

/// Every project some definitions touch. `Default` is the empty union.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUnion {
    /// Canonical project roots, deduplicated, first seen first.
    pub projects: Vec<String>,
    /// Workspaces of temporary projects not created yet.
    pub pending_workspaces: Vec<String>,
    /// Stored members that resolve to no project any more (the card names them; a run fails there).
    pub missing: Vec<String>,
    /// Sub-workflows reached through `workflow` blocks (recursively), with their names.
    pub children: Vec<WorkflowUnionChild>,
}

/// A definition as [`workflow_union`] reads it: `{ id?, project?, nodes? }` with its members already taken (`members_of`, pure), so
/// that a caller holding blocks no schema has read can build them itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnionDefinition {
    pub id: Option<String>,
    pub members: WorkflowMembers,
}

impl UnionDefinition {
    /// `{ project, nodes }`: a definition without an id.
    pub fn new(project: Option<&WorkflowProject>, nodes: &[WorkflowNode]) -> Self {
        Self { id: None, members: members_of(project, nodes) }
    }
}

impl From<&Workflow> for UnionDefinition {
    fn from(workflow: &Workflow) -> Self {
        Self { id: Some(workflow.id.clone()), members: members_of(Some(&workflow.project), &workflow.nodes) }
    }
}

/// `if (!list.includes(value)) list.push(value)`.
fn push_new(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|seen| seen == value) {
        list.push(value.to_owned());
    }
}

/// `members_of` blocks no schema has read, as the daemon or a caller sends them: one this build cannot read costs only itself, never the
/// call.
pub fn stored_members<'v>(project: Option<&WorkflowProject>, nodes: impl IntoIterator<Item = &'v Value>) -> WorkflowMembers {
    let mut members = members_of(project, &[]);
    for node in nodes {
        members.projects.extend(json::non_empty(json::get_str(node, &["projectOverride"])).map(str::to_owned));
        if json::get_str(node, &["type"]) == Some("workflow") {
            members.child_ids.extend(json::non_empty(json::get_str(node, &["config", "workflowId"])).map(str::to_owned));
        }
    }
    members
}

async fn add_members(api: &dyn DaemonApi, union: &mut WorkflowUnion, members: &WorkflowMembers) {
    for path in &members.projects {
        match canonical_project(api, path).await {
            None => push_new(&mut union.missing, path),
            Some(project) => push_new(&mut union.projects, &project.canonical),
        }
    }
    for workspace in &members.pending_workspaces {
        push_new(&mut union.pending_workspaces, workspace);
    }
}

/// The union of every project `definitions` touch, sub-workflows included (a `workflow` block runs its child in the child's own
/// projects: they are part of what the parent does): `workflow_union(api, [&current, &after])`. Stored members are lenient: a project
/// removed since is listed in `missing`, not refused, so a broken workflow can still be fixed or deleted; members a caller names in
/// ARGUMENTS are resolved strictly before they reach here (`PROJECT_NOT_FOUND`). Children are read up to the sub-workflow depth cap,
/// each once (a cycle stops).
pub async fn workflow_union(
    api: &dyn DaemonApi,
    definitions: impl IntoIterator<Item = impl Into<UnionDefinition>>,
) -> Result<WorkflowUnion> {
    let definitions: Vec<UnionDefinition> = definitions.into_iter().map(Into::into).collect();
    let mut union = WorkflowUnion::default();
    let mut seen: HashSet<String> = definitions.iter().filter_map(|definition| definition.id.clone()).collect();
    let mut frontier: Vec<String> = vec![];
    for UnionDefinition { members, .. } in definitions {
        add_members(api, &mut union, &members).await;
        frontier.extend(members.child_ids);
    }
    for _ in 0..WORKFLOW_LIMITS.max_sub_workflow_depth {
        if frontier.is_empty() {
            break;
        }
        for child_id in std::mem::take(&mut frontier) {
            if !seen.insert(child_id.clone()) {
                continue;
            }
            let res = get(api, &workflow_routes::workflow(&child_id)).await?;
            if res.status >= 400 {
                // A missing child is a validation problem the card shows; anything else is a real failure.
                if res.status != 404 {
                    return Err(workflow_error(&res).into());
                }
                union.children.push(WorkflowUnionChild { workflow_id: child_id, ..Default::default() });
                continue;
            }
            let child = res.body.get("workflow").unwrap_or(&Value::Null);
            let project: Option<WorkflowProject> = child.get("project").and_then(|project| json::from_ref(project).ok());
            let members = stored_members(project.as_ref(), records(child.get("nodes")));
            union.children.push(WorkflowUnionChild {
                workflow_id: child_id,
                name: Some(text_of(child, "name")),
                revision: json::get_int(child, &["revision"]),
                enabled: json::get_bool(child, &["enabled"]),
                project,
            });
            add_members(api, &mut union, &members).await;
            frontier.extend(members.child_ids);
        }
    }
    Ok(union)
}

/// What a card needs for grants: the [`ApprovalPreview`] fields [`union_grant_fields`] and [`caller_parts`] decide.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowGrantFields {
    pub child_workflow_ids: Option<Vec<String>>,
    pub caller_workflow_ids: Option<Vec<String>>,
    /// `Some(true)` or absent.
    pub ungrantable: Option<bool>,
}

impl WorkflowGrantFields {
    /// `{ ...preview, ...fields }`: an absent field leaves the preview's as it is.
    pub fn apply_to(self, preview: &mut ApprovalPreview) {
        let Self { child_workflow_ids, caller_workflow_ids, ungrantable } = self;
        if child_workflow_ids.is_some() {
            preview.child_workflow_ids = child_workflow_ids;
        }
        if caller_workflow_ids.is_some() {
            preview.caller_workflow_ids = caller_workflow_ids;
        }
        if ungrantable.is_some() {
            preview.ungrantable = ungrantable;
        }
    }
}

/// What a card needs for grants: every sub-workflow the call runs must be covered by the same grant (`child_workflow_ids`), and a
/// member that no longer resolves to a project, or a sub-workflow that does not exist, can be judged by no grant: fail closed
/// (`ungrantable`).
pub fn union_grant_fields(union: &WorkflowUnion) -> WorkflowGrantFields {
    let children = &union.children;
    WorkflowGrantFields {
        child_workflow_ids: (!children.is_empty()).then(|| children.iter().map(|child| child.workflow_id.clone()).collect()),
        caller_workflow_ids: None,
        // A member that no longer resolves, or a sub-workflow that does not exist: no grant can judge it.
        ungrantable: (!union.missing.is_empty() || children.iter().any(|child| child.name.is_none())).then_some(true),
    }
}

// Callers: the workflows that run one as a sub-workflow (the reverse direction)

/// A workflow that runs another as a sub-workflow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowCaller {
    pub workflow_id: String,
    pub name: String,
    pub enabled: bool,
}

/// Every workflow that runs `workflow_id` as a sub-workflow, directly or through others (the reverse of the union's children): a change
/// to it changes what they run. From the daemon's reference index (one read). `None` when they are unknown (the index cannot tell, or
/// cannot be read): the caller fails closed (`ungrantable`).
pub async fn workflow_callers(api: &dyn DaemonApi, workflow_id: &str) -> Result<Option<Vec<WorkflowCaller>>> {
    let res = get(api, &workflow_routes::workflow_references(workflow_id)).await?;
    if res.status >= 400 {
        return Ok(None);
    }
    let Some(callers) = json::get_array(&res.body, &["callers"]) else { return Ok(None) };
    let mut found = vec![];
    for caller in callers {
        // A route from another build may send anything: an entry without an id is a caller nobody can judge.
        let Some(id) = json::get_str(caller, &["workflowId"]) else { return Ok(None) };
        if id == workflow_id {
            continue;
        }
        found.push(WorkflowCaller {
            workflow_id: id.to_owned(),
            name: json::get_str(caller, &["name"]).unwrap_or(id).to_owned(),
            enabled: json::get_bool(caller, &["enabled"]) != Some(false),
        });
    }
    Ok(Some(found))
}

const CALLERS_PIN: &str = "callers:";
const UNKNOWN: &str = "unknown";

/// The pin of what a card showed about `workflow_id`'s callers: their ids, sorted (`unknown` when they were).
pub fn callers_pin(workflow_id: &str, callers: Option<&[WorkflowCaller]>) -> IndexMap<String, String> {
    let value = match callers {
        None => UNKNOWN.to_owned(),
        Some(callers) => {
            let ids: IndexSet<&str> = callers.iter().map(|caller| caller.workflow_id.as_str()).collect();
            let mut ids: Vec<&str> = ids.into_iter().collect();
            sort::sort(&mut ids);
            ids.join(",")
        }
    };
    [(format!("{CALLERS_PIN}{workflow_id}"), value)].into()
}

/// The write's `expect_callers` precondition from a card's pins: the callers it showed, which the daemon re-checks in the same step as
/// the write (409 `CALLERS_CHANGED`). `None` without such a pin, or when the card showed them as unknown (the user approved not
/// knowing).
pub fn expected_callers(pins: Option<&IndexMap<String, String>>, workflow_id: &str) -> Option<Vec<String>> {
    match pins?.get(&format!("{CALLERS_PIN}{workflow_id}"))?.as_str() {
        UNKNOWN => None,
        "" => Some(vec![]),
        ids => Some(ids.split(',').map(str::to_owned).collect()),
    }
}

rt::string_enum! {
    /// What a card does to the workflow whose callers [`caller_parts`] names.
    pub enum CallerVerb { Change = "change", Delete = "delete" }
}

/// What [`caller_parts`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallerParts {
    pub sections: Vec<ApprovalPreviewSection>,
    pub grant: WorkflowGrantFields,
}

/// The card's part for the workflows that run this one: the fields naming each, and the grant fields (`caller_workflow_ids`; unreadable
/// → `ungrantable`).
pub fn caller_parts(callers: Option<&[WorkflowCaller]>, verb: CallerVerb) -> CallerParts {
    let Some(callers) = callers else {
        return CallerParts {
            sections: vec![caution("Orquester could not check which workflows run this one as a sub-workflow, so no grant can cover this call.")],
            grant: WorkflowGrantFields { ungrantable: Some(true), ..Default::default() },
        };
    };
    if callers.is_empty() {
        return CallerParts::default();
    }
    let effect = match verb {
        CallerVerb::Delete => "deleting it makes their sub-workflow block fail",
        CallerVerb::Change => "this change changes what they run",
    };
    let caller_row = |caller: &WorkflowCaller| row(&caller.name, format!("{}{}", caller.workflow_id, if caller.enabled { "" } else { " (disabled)" }));
    CallerParts {
        sections: vec![fields(
            format!("Workflows that run it as a sub-workflow ({effect}; a chat grant covers this only if it covers them too)"),
            callers.iter().map(caller_row).collect(),
        )],
        grant: WorkflowGrantFields { caller_workflow_ids: Some(callers.iter().map(|caller| caller.workflow_id.clone()).collect()), ..Default::default() },
    }
}

// Secrets: a change to what a workflow does with one is never granted

/// `node.config ?? {}`.
fn config_or_empty(node: &impl NodeLike) -> Value {
    match node.config_view() {
        NodeConfigView::Typed(config) => config.config_value(),
        NodeConfigView::Raw(Value::Null) => Map::new().into(),
        NodeConfigView::Raw(config) => config.clone(),
    }
}

/// A Code block's entry that takes nothing, or a destructured list of plain names, one level nested. Quotes, `/`, `[`, `\` and `.` (a string,
/// a comment, a computed key, a rest element) are not read.
static PLAIN_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    let list = r#"\{(?:[^{}\[\]\\"'`/.]|\{[^{}\[\]\\"'`/.]*\})*\}"#;
    let parameter = format!(r"\(\s*(?:{list}\s*(?:=\s*\{{\s*\}}\s*)?)?\)");
    let entry = format!(r"\bexport\s+default\b\s*(?:async\b\s*)?(?:function\b\s*[\w$]*\s*{parameter}|{parameter}\s*=>)");
    Regex::new(&entry, "g").expect("a valid pattern")
});

/// Whether a block can read a workflow secret: a `{{ secrets.NAME }}` template in any config field (HTTP URL/headers/query/body, a
/// Shell `env` value, an agent prompt…) or, in a Code block, the `secrets` argument used in its body (the standard
/// `function ({ …, secrets, … })` signature alone does not count) or an entry that can reach its argument whole. Textual, so
/// best-effort for Code (its process receives every secret); over-matching only costs a card.
fn block_uses_secrets(node: &impl NodeLike) -> bool {
    let config = config_or_empty(node);
    if node.node_type() == WorkflowNodeType::Code {
        let source = json::get_str(&config, &["source"]).map_or_else(|| json::stringify(&config), str::to_owned);
        // An export that may be the block's entry, besides one that takes a plain list.
        if re!(r"\barguments\b").test(&source) || re!(r"\bexport\s*(?:default\b|[{*/])").test(&PLAIN_ENTRY.replace(&source, " ")) {
            return true;
        }
        // A module's destructured argument list: `function ({ input, secrets, … })`, `({ … }) =>`.
        let lists = re!(r"function\s*\w*\s*\(\s*\{[^}]*\}\s*\)|\(\s*\{[^}]*\}\s*\)\s*=>", "g");
        // `secrets` first taken there under its own name, which reads nothing by itself; a rename (`secrets: s`) or a later default
        // (`s = [secrets]`) gives it another name.
        let argument = re!(r"([{,]\s*)secrets(?=\s*[,}=])");
        let body = lists.replace_with(&source, |list| argument.replace(list.text(), "$1"));
        return re!(r"\bsecrets\b").test(&body);
    }
    secret_template().test(&template_text(&config))
}

/// A block's config as text to search for templates: its JSON with every escape (a newline, a tab, a quote) as a space, so none joins
/// the word after it.
fn template_text(config: &Value) -> String {
    re!(r"\\.", "g").replace(&json::stringify(config), " ")
}

/// A `{{ secrets… }}` template (any field): `secrets` as its root, not a block or key of that name.
fn secret_template() -> &'static Regex {
    re!(r"\{\{\s*secrets\b", "g")
}

/// Whether a secret-reading block also takes data another block shapes (code reads `nodes`/`input`; a non-secret template).
fn interpolates_other_data(node: &impl NodeLike) -> bool {
    if node.node_type() == WorkflowNodeType::Code {
        return true;
    }
    let text = template_text(&config_or_empty(node));
    // Any template other than a secret's: the block interpolates data another block can shape.
    text.matches("{{").count() > secret_template().match_all(&text).count()
}

/// Whether an edit changes what the workflow does with a secret; then no grant covers it and the user approves every such call
/// (`ungrantable`): an edit that adds or changes a block that reads a secret, or makes one newly reachable (`touched`, the graph diff's
/// set), or changes a block upstream of one that also interpolates other blocks' data (that can retarget it: an HTTP URL built from an
/// earlier block's output). `after`: a [`Workflow`], or a `GraphView` over raw blocks.
pub fn changes_secret_use<G: GraphLike + ?Sized>(after: &G, touched: &IndexSet<String>) -> bool {
    let mut users = after.nodes().iter().filter(|node| block_uses_secrets(*node));
    users.any(|node| {
        touched.contains(node.id()) || (interpolates_other_data(node) && upstream_of(after, node.id()).iter().any(|id| touched.contains(id)))
    })
}

/// The card's note when [`changes_secret_use`]: why no grant is offered.
pub static SECRET_USE_NOTE: LazyLock<ApprovalPreviewSection> = LazyLock::new(|| {
    caution("This changes a block that reads a workflow secret (or what feeds it): a chat grant never covers such a change, so it asks you every time.")
});

/// Whether a chat grant could be offered on this card at all (the executor and the port decide; this only keeps the card's wording
/// true): a full-access chat that is not workflow-owned, a union inside its own project, nothing missing.
pub async fn union_grantable(api: &dyn DaemonApi, union: &WorkflowUnion, caller: &ToolCaller) -> bool {
    let Some(caller) = caller.thread() else { return false };
    if !is_full_access(caller) || caller.workflow_owned || caller.project_path.is_empty() {
        return false;
    }
    if union_grant_fields(union).ungrantable == Some(true) || !union.pending_workspaces.is_empty() {
        return false;
    }
    let own = canonical_project(api, &caller.project_path).await;
    own.is_some_and(|own| union.projects.iter().all(|path| *path == own.canonical))
}

/// The union as the gate judges it: a claim of its `projects` and `pending_projects` alone (`ScopeClaim { writes, ..union_scope(&u) }`).
pub fn union_scope(union: &WorkflowUnion) -> ScopeClaim {
    let pending = |workspace: &String| PendingProject { workspace: workspace.clone() };
    ScopeClaim {
        projects: union.projects.clone(),
        pending_projects: (!union.pending_workspaces.is_empty()).then(|| union.pending_workspaces.iter().map(pending).collect()),
        ..Default::default()
    }
}

/// A workflow's HOME as reads and run control judge it: its existing project (when it still is one), or its temporary project's
/// workspace; a claim of `projects` and `pending_projects` alone. The definition belongs there; the union is what it changes and runs
/// in (Admin).
pub async fn home_scope(api: &dyn DaemonApi, project: Option<&WorkflowProject>) -> ScopeClaim {
    match project {
        Some(WorkflowProject::Temp { workspace, .. }) => {
            ScopeClaim { pending_projects: Some(vec![PendingProject { workspace: workspace.clone() }]), ..Default::default() }
        }
        Some(WorkflowProject::Existing { project_path, .. }) => {
            let canonical = canonical_project(api, project_path).await;
            ScopeClaim { projects: canonical.into_iter().map(|project| project.canonical).collect(), ..Default::default() }
        }
        Some(WorkflowProject::Other(_)) | None => ScopeClaim::default(),
    }
}

// Saved prompts a workflow references

/// A saved prompt as a card shows and pins it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferencedPrompt {
    pub id: String,
    pub title: String,
    pub body: String,
    pub sha256: String,
}

/// Prompts by id, in the order asked; `None`: no such prompt.
pub type ReferencedPrompts = IndexMap<String, Option<ReferencedPrompt>>;

/// `String(record[key] ?? fallback)`.
fn text_or(record: &Value, key: &str, fallback: &str) -> String {
    match record.get(key) {
        None | Some(Value::Null) => fallback.to_owned(),
        Some(value) => json::string(value),
    }
}

/// `String(record[key])`.
fn text_of(record: &Value, key: &str) -> String {
    record.get(key).map_or_else(|| "undefined".to_owned(), json::string)
}

/// The current body of every prompt in `ids` (`None`: no such prompt; the block fails at run, and validation says so), each read by id
/// (`GET /api/saved-prompts/:id`): the very lookup the engine renders an agent block's saved prompt with, so a card shows and pins what a
/// run would use, a repository prompt no current checkout lists too. Any refusal but 404 fails the call: a card never calls a prompt
/// missing that it could not read.
pub async fn resolve_saved_prompts(api: &dyn DaemonApi, ids: &[String]) -> Result<ReferencedPrompts> {
    let mut found = ReferencedPrompts::new();
    for id in ids {
        if found.contains_key(id) {
            continue;
        }
        let res = get(api, &format!("/api/saved-prompts/{}", encode_uri_component(id))).await?;
        if res.status == 404 {
            found.insert(id.clone(), None);
            continue;
        }
        let answer: Value = expect_ok(res)?;
        let prompt = json::get_str(&answer, &["body"]).map(|body| ReferencedPrompt {
            id: id.clone(),
            title: text_or(&answer, "title", ""),
            body: body.to_owned(),
            sha256: crypto::sha256_hex(body),
        });
        found.insert(id.clone(), prompt);
    }
    Ok(found)
}

/// A workflow that references a saved prompt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptWorkflowUse {
    pub workflow_id: String,
    pub name: String,
    /// The workspace of its own project, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// For `update_saved_prompts`: every workflow whose agent blocks reference `prompt_id`. A non-empty
/// answer makes an agent's update/delete of that prompt Admin `workflows`
/// (`ApprovalPreview::workflow_referenced_prompt`, never grantable); the card names these workflows.
/// From the daemon's reference index (one read). `None` when the answer may be incomplete (a definition
/// this build cannot read) or cannot be read: the caller treats the prompt as used, fail closed.
pub async fn workflows_referencing_prompt(api: &dyn DaemonApi, prompt_id: &str) -> Result<Option<Vec<PromptWorkflowUse>>> {
    let res = get(api, &workflow_routes::prompt_references(prompt_id)).await?;
    if res.status >= 400 || res.body.get("unknownReason").is_some() {
        return Ok(None);
    }
    let Some(workflows) = json::get_array(&res.body, &["workflows"]) else { return Ok(None) };
    let mut uses = vec![];
    for entry in workflows {
        let Some(id) = json::get_str(entry, &["workflowId"]) else { return Ok(None) };
        uses.push(PromptWorkflowUse {
            workflow_id: id.to_owned(),
            name: json::get_str(entry, &["name"]).unwrap_or(id).to_owned(),
            workspace: json::get_str(entry, &["workspace"]).map(str::to_owned),
        });
    }
    Ok(Some(uses))
}

// Pins

const WORKFLOW_PIN: &str = "workflow:";
const PROMPT_PIN: &str = "prompt:";
const MISSING: &str = "missing";

/// The pin's name for a workflow's revision.
pub fn workflow_pin(workflow_id: &str) -> String {
    format!("{WORKFLOW_PIN}{workflow_id}")
}

/// `{ id, revision }` of a workflow, as the pins read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowRevision<'a> {
    pub id: &'a str,
    pub revision: i64,
}

impl<'a> From<&'a Workflow> for WorkflowRevision<'a> {
    fn from(workflow: &'a Workflow) -> Self {
        Self { id: &workflow.id, revision: workflow.revision }
    }
}

/// What a prompt's pin holds: its body's hash, or `missing`.
fn pinned_hash(prompt: Option<&ReferencedPrompt>) -> &str {
    prompt.map_or(MISSING, |prompt| &prompt.sha256)
}

/// Pins for a preview: the workflow's revision (when it exists), every sub-workflow's revision (or `missing`) the union reached, and
/// every prompt the card showed.
pub fn preview_pins(
    workflow: Option<WorkflowRevision<'_>>,
    prompts: &ReferencedPrompts,
    union: Option<&WorkflowUnion>,
) -> IndexMap<String, String> {
    let revision_or_missing = |revision: Option<i64>| revision.map_or_else(|| MISSING.to_owned(), |revision| revision.to_string());
    let mut pins = IndexMap::new();
    if let Some(workflow) = workflow {
        pins.insert(workflow_pin(workflow.id), workflow.revision.to_string());
    }
    for child in union.iter().flat_map(|union| &union.children) {
        pins.insert(workflow_pin(&child.workflow_id), revision_or_missing(child.name.as_ref().and(child.revision)));
    }
    for (id, prompt) in prompts {
        pins.insert(format!("{PROMPT_PIN}{id}"), pinned_hash(prompt.as_ref()).to_owned());
    }
    pins
}

/// How a gated call passed: a card the user approved, or this chat's grant (no card). `ctx.approval`'s `outcome`.
pub type PassedBy = CallApprovalOutcome;

/// "after the user approved the card" / "after this chat's grant allowed the call".
pub fn passed_phrase(via: Option<PassedBy>) -> &'static str {
    match via {
        Some(PassedBy::Granted) => "after this chat's grant allowed the call",
        _ => "after the user approved the card",
    }
}

/// [`verify_pins`]'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct VerifyPinsOptions<'a> {
    /// The definition the caller just read (it saves a read).
    pub current: Option<WorkflowRevision<'a>>,
    pub via: Option<PassedBy>,
    /// A create has no workflow yet: every workflow pin is a sub-workflow.
    pub creating: bool,
}

fn stale(what: &str, via: Option<PassedBy>) -> rt::Error {
    let after = passed_phrase(via);
    let message = format!("{what} changed {after}; nothing was done. Re-read it (get_workflow) and call again: what was allowed is what runs.");
    ToolError::new("PREVIEW_STALE", message).into()
}

/// A workflow's revision now, `None` when it no longer exists. The definition itself is not read.
async fn current_revision(api: &dyn DaemonApi, id: &str) -> Result<Option<String>> {
    let res = get(api, &workflow_routes::workflow(id)).await?;
    if res.status < 400 {
        return Ok(Some(text_of(res.body.get("workflow").unwrap_or(&Value::Null), "revision")));
    }
    let error = workflow_error(&res);
    if error.code == "WORKFLOW_NOT_FOUND" { Ok(None) } else { Err(error.into()) }
}

/// Re-verify a card's pins immediately before the write: the workflow's revision, then each shown prompt's body hash. Any
/// mismatch is `PREVIEW_STALE`, nothing written. No pins: nothing to verify.
pub async fn verify_pins(api: &dyn DaemonApi, pins: Option<&IndexMap<String, String>>, opts: VerifyPinsOptions<'_>) -> Result<()> {
    let Some(pins) = pins else { return Ok(()) };
    let mut workflow_pins = pins.iter().filter_map(|(key, value)| Some((key.strip_prefix(WORKFLOW_PIN)?, value))).peekable();
    // The workflow the call is about: the one read, else the first workflow pin (`preview_pins` writes it first). A create has none
    // yet: every workflow pin is a sub-workflow.
    let parent_id = if opts.creating { None } else { opts.current.map(|current| current.id).or_else(|| workflow_pins.peek().map(|(id, _)| *id)) };
    for (id, value) in workflow_pins {
        let current = match opts.current {
            Some(current) if current.id == id => Some(current.revision.to_string()),
            _ => current_revision(api, id).await?,
        };
        let what = if Some(id) == parent_id { "The workflow".to_owned() } else { format!("The sub-workflow {id}") };
        match current {
            None if value != MISSING => return Err(stale(&what, opts.via)),
            Some(revision) if revision != *value => {
                return Err(stale(&format!("{what} (revision {value} → {revision})"), opts.via));
            }
            _ => {}
        }
    }
    let prompt_ids: Vec<String> = pins.keys().filter_map(|key| key.strip_prefix(PROMPT_PIN)).map(str::to_owned).collect();
    if prompt_ids.is_empty() {
        return Ok(());
    }
    let now = resolve_saved_prompts(api, &prompt_ids).await?;
    for id in &prompt_ids {
        let prompt = now.get(id).and_then(Option::as_ref);
        if Some(pinned_hash(prompt)) != pins.get(&format!("{PROMPT_PIN}{id}")).map(String::as_str) {
            let shown = prompt.map_or_else(|| id.clone(), |prompt| format!("\"{}\"", clip_text(&prompt.title, 80)));
            return Err(stale(&format!("The saved prompt {shown}"), opts.via));
        }
    }
    Ok(())
}

/// After a run started: the first sub-workflow whose revision the run froze (`sub_workflow_revisions`, the engine's map) differs from
/// the card's pin ("wf-child (revision 2 → 3)"), or `None` when every pinned child is what the run will run (a `missing` pin: not frozen
/// either).
pub fn frozen_child_mismatch(pins: &IndexMap<String, String>, parent_id: &str, frozen: Option<&IndexMap<String, i64>>) -> Option<String> {
    for (key, value) in pins {
        let Some(id) = key.strip_prefix(WORKFLOW_PIN).filter(|id| *id != parent_id) else { continue };
        let ran = frozen.and_then(|frozen| frozen.get(id)).map(i64::to_string);
        let expected = (value != MISSING).then_some(value);
        if ran.as_ref() != expected {
            return Some(format!("{id} (revision {value} → {})", ran.as_deref().unwrap_or(MISSING)));
        }
    }
    None
}

// Preview sections

/// Each workspace's git account label, by workspace name (best effort: a card still opens without them).
pub async fn git_identities(api: &dyn DaemonApi) -> IndexMap<String, String> {
    let mut labels = IndexMap::new();
    // A card names what it can.
    let Ok((workspaces, accounts)) = rt::promise::finish2(get(api, "/api/workspaces"), get(api, "/api/accounts")).await else { return labels };
    let (true, Value::Array(workspaces)) = (workspaces.status < 400, &workspaces.body) else { return labels };
    let mut by_id: HashMap<&str, &Value> = HashMap::new();
    if accounts.status < 400
        && let Value::Array(accounts) = &accounts.body
    {
        by_id.extend(accounts.iter().filter_map(|account| Some((json::get_str(account, &["id"])?, account))));
    }
    for workspace in workspaces {
        let account = json::non_empty(json::get_str(workspace, &["gitAccountId"])).and_then(|id| by_id.get(id).copied());
        let text = |key| account.and_then(|account| json::non_empty(json::get_str(account, &[key])));
        if let (Some(name), Some(label)) = (json::get_str(workspace, &["name"]), text("label")) {
            let login = text("login").map(|login| format!(" ({login})")).unwrap_or_default();
            labels.insert(name.to_owned(), format!("{label}{login}"));
        }
    }
    labels
}

/// [`union_sections`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnionSectionsOptions {
    /// A grant chosen on this card really records the sub-workflows too (grantable update / run / create cards).
    pub children_join_grant: bool,
}

/// The union with each member's git identity (a workflow runs with each member project's workspace identity), the caller's own
/// project marked, temp workspaces and missing members named.
pub async fn union_sections(
    api: &dyn DaemonApi,
    union: &WorkflowUnion,
    caller: &ToolCaller,
    opts: UnionSectionsOptions,
) -> Vec<ApprovalPreviewSection> {
    let identities = git_identities(api).await;
    let own = match caller.thread() {
        Some(caller) if !caller.project_path.is_empty() => canonical_project(api, &caller.project_path).await.map(|project| project.canonical),
        _ => None,
    };
    let identity = |workspace: &str| identities.get(workspace).map_or_else(|| "git: the default identity".to_owned(), |label| format!("git: {label}"));
    let mut rows = vec![];
    for path in &union.projects {
        let label = canonical_label(path);
        let git = identity(label.split('/').next().unwrap_or_default());
        rows.push(if Some(path) == own.as_ref() { row(format!("{label} (this chat's project)"), git) } else { flagged_row(label, git) });
    }
    for workspace in &union.pending_workspaces {
        rows.push(flagged_row(format!("A new temporary project in workspace {workspace} (each run)"), identity(workspace)));
    }
    if rows.is_empty() {
        rows.push(row("Projects", "none"));
    }
    let mut sections = vec![fields("Runs in these projects", rows)];
    let revision_of = |child: &WorkflowUnionChild| child.revision.map_or_else(|| "?".to_owned(), |revision| revision.to_string());
    for child in &union.children {
        let id = &child.workflow_id;
        let Some(name) = &child.name else {
            sections.push(caution(format!("A block runs the workflow {id}, which does not exist: that block will fail.")));
            continue;
        };
        // Disabled means "no triggers of its own": a workflow meant only to be called by others is disabled on purpose. Said once,
        // neutrally, in its line, and kept on the card so the user knows what the block runs.
        let disabled = if child.enabled == Some(false) {
            " It is disabled — runs only when another workflow calls it or you run it manually (Run now)."
        } else {
            ""
        };
        let place = child.project.as_ref().map_or_else(|| "its project".to_owned(), |project| workflow_project_label(project, &api.workspaces_dir()));
        let revision = revision_of(child);
        sections.push(titled_text(
            "Sub-workflow",
            format!("Runs the workflow \"{name}\" ({id}, revision {revision}) in {place}; its projects are counted above.{disabled}"),
        ));
    }
    if !union.children.is_empty() {
        // A chat grant chosen on this card covers these too: each is named, with the revision it is at. The title says so only
        // where a grant chosen on this card really records them (grantable update / run / create cards).
        let title = if opts.children_join_grant { "Workflows it also runs (a chat grant chosen here covers them too)" } else { "Workflows it also runs" };
        let child_row = |child: &WorkflowUnionChild| match &child.name {
            None => flagged_row(&child.workflow_id, "missing"),
            Some(name) => {
                let disabled = if child.enabled == Some(false) { ", disabled" } else { "" };
                flagged_row(format!("{name} ({})", child.workflow_id), format!("revision {}{disabled}", revision_of(child)))
            }
        };
        sections.push(fields(title, union.children.iter().map(child_row).collect()));
    }
    for path in &union.missing {
        sections.push(caution(format!("{path} is no longer a project: blocks that run there will fail.")));
    }
    sections
}

/// `JSON.stringify(value, null, 2)`.
fn pretty(value: &impl Serialize) -> String {
    json::stringify_pretty(value, 2)
}

/// " (disabled)" of a disabled block.
fn disabled_mark(node: &WorkflowNode) -> &'static str {
    if node.disabled == Some(true) { " (disabled)" } else { "" }
}

fn node_title(node: &WorkflowNode, label: &str) -> String {
    format!("{label} · {}{}", node.name, disabled_mark(node))
}

/// The fields every block may carry beside its config.
fn node_extras(node: &WorkflowNode, workspaces_dir: &str) -> Vec<ApprovalPreviewFieldRow> {
    let mut rows = vec![];
    if let Some(path) = json::non_empty(node.project_override.as_deref()) {
        rows.push(flagged_row("Runs in", project_label(path, workspaces_dir)));
    }
    if let Some(retry) = &node.retry {
        rows.push(row("Retry", format!("{} tries, {}s apart", retry.max_tries, num::to_string(retry.delay_seconds))));
    }
    if let Some(minutes) = node.timeout_minutes {
        rows.push(row("Timeout", format!("{} min", num::to_string(minutes))));
    }
    rows
}

/// The records of a list; none when it is no list.
fn records(list: Option<&Value>) -> impl Iterator<Item = &Value> {
    list.and_then(Value::as_array).into_iter().flatten().filter(|entry| entry.is_object())
}

/// `{name, value}` pairs as rows labelled `<prefix> <name>`.
fn key_value_rows(prefix: &str, list: Option<&Value>) -> Vec<ApprovalPreviewFieldRow> {
    records(list).map(|entry| row(format!("{prefix} {}", text_or(entry, "name", "")), text_or(entry, "value", ""))).collect()
}

/// One agent of a chain, tried in order.
fn chain_row(index: usize, entry: &Value) -> ApprovalPreviewFieldRow {
    let accounts = entry.get("accounts").filter(|accounts| accounts.is_object()).unwrap_or(&Value::Null);
    let options: Vec<String> = records(entry.get("options")).map(|option| format!("{}={}", text_of(option, "id"), text_of(option, "value"))).collect();
    let options = if options.is_empty() { String::new() } else { format!(" ({})", options.join(", ")) };
    let pool = match accounts.get("accounts").and_then(Value::as_array) {
        Some(ids) if !ids.is_empty() => format!("accounts {}", ids.iter().map(json::string).collect::<Vec<_>>().join(", ")),
        _ => "any account".to_owned(),
    };
    let label = if index == 0 { "Agent".to_owned() } else { format!("Fallback {index}") };
    let strategy = text_or(accounts, "strategy", "least-used");
    row(label, format!("{} · {}{options} · {strategy}, {pool}", text_of(entry, "agent"), text_of(entry, "model")))
}

/// An agent block's other settings where they differ from the defaults, and all it must report.
fn agent_settings(config: &Value) -> Vec<ApprovalPreviewFieldRow> {
    let truthy = |entry: &Value, key: &str| entry.get(key).filter(|value| json::truthy(value)).map(json::string);
    let described = |text: String, entry: &Value| match truthy(entry, "description") {
        Some(description) => format!("{text}: {description}"),
        None => text,
    };
    let outcome = |entry: &Value| {
        let label = truthy(entry, "label").map(|label| format!(" ({label})")).unwrap_or_default();
        described(format!("{}{label}", text_of(entry, "id")), entry)
    };
    let output = |entry: &Value| {
        let kind = match entry.get("values").and_then(Value::as_array) {
            Some(values) => values.iter().map(json::string).collect::<Vec<_>>().join(" | "),
            None => text_of(entry, "type"),
        };
        let optional = if entry.get("required") == Some(&Value::Bool(false)) { ", optional" } else { "" };
        described(format!("{} ({kind}{optional})", text_of(entry, "name")), entry)
    };
    let mut rows = vec![];
    let outcomes: Vec<String> = records(config.get("outcomes")).map(outcome).collect();
    if !outcomes.is_empty() {
        rows.push(row("Outcomes", outcomes.join("; ")));
    }
    let outputs: Vec<String> = records(config.get("outputs")).map(output).collect();
    if !outputs.is_empty() {
        rows.push(row("Outputs", outputs.join("; ")));
    }
    if config.get("autonomyNote") == Some(&Value::Bool(false)) {
        rows.push(row("Tell the agent no one will reply", "no"));
    }
    if json::get_str(config, &["whenOnlyWatchLoopsRemain"]) == Some("wait") {
        rows.push(row("If it leaves a process running", "waits until it ends"));
    }
    let burnt = config.get("whenAllBurnt").unwrap_or(&Value::Null);
    if json::get_str(burnt, &["kind"]) == Some("wait-for-reset") {
        rows.push(row("If every account is out of quota", format!("waits up to {} h for quota", text_of(burnt, "maxWaitHours"))));
    }
    rows
}

fn agent_sections(
    node: &WorkflowNode,
    config: &Value,
    extras: Vec<ApprovalPreviewFieldRow>,
    prompts: &ReferencedPrompts,
    profiles: &IndexMap<String, String>,
) -> Vec<ApprovalPreviewSection> {
    let mut rows: Vec<ApprovalPreviewFieldRow> = records(config.get("chain")).enumerate().map(|(index, entry)| chain_row(index, entry)).collect();
    // Workflow agent sessions run unattended in Full access (`workflows/agent/create.rs`).
    rows.push(flagged_row("Permission mode", "Full access, unattended"));
    let session = config.get("session").filter(|session| session.is_object()).unwrap_or(&Value::Null);
    let session_text = if json::get_str(session, &["kind"]) == Some("continue") {
        format!("continues the session of block {}", text_of(session, "fromNode"))
    } else {
        let title = session.get("title").filter(|title| json::truthy(title)).map(|title| format!(" \"{}\"", json::string(title)));
        format!("a new chat{}", title.unwrap_or_default())
    };
    rows.push(row("Session", session_text));
    // A continued chat keeps the profile it was opened with.
    if json::get_str(session, &["kind"]) != Some("continue") {
        let profile = text_or(config, "profileId", "Global");
        rows.push(row("Agent Profile", profiles.get(&profile).cloned().unwrap_or(profile)));
    }
    rows.push(row("Runs up to", format!("{} min", text_or(config, "maxMinutes", "240"))));
    rows.extend(agent_settings(config));
    rows.extend(extras);
    let mut sections = vec![fields(node_title(node, "Agent"), rows)];
    let name = &node.name;
    let prompt = config.get("prompt").filter(|prompt| prompt.is_object()).unwrap_or(&Value::Null);
    if json::get_str(prompt, &["kind"]) != Some("saved") {
        sections.push(code(format!("Prompt · {name}"), "markdown", text_or(prompt, "text", "")));
        return sections;
    }
    let id = text_of(prompt, "promptId");
    sections.push(match prompts.get(&id).and_then(Option::as_ref) {
        Some(saved) => ApprovalPreviewSection::Code {
            title: format!("Saved prompt \"{}\" · {name}", saved.title),
            language: Some("markdown".to_owned()),
            text: saved.body.clone(),
            partial: None,
            sha256: Some(saved.sha256.clone()),
        },
        None => caution(format!("Block {name} uses the saved prompt {id}, which does not exist: it will fail.")),
    });
    if let Some(append) = json::non_empty(json::get_str(prompt, &["append"])) {
        sections.push(code(format!("Appended to the prompt · {name}"), "markdown", append));
    }
    sections
}

/// One block, complete: code and shell sources in full, an HTTP request whole (secret refs by name; a definition never holds a
/// value), an agent's chain, session, accounts, profile (its name in `profiles`, by id), settings and its prompt in full (a saved prompt's
/// current body, labelled with its title), anything else as its config JSON.
pub fn block_sections(node: &WorkflowNode, prompts: &ReferencedPrompts, profiles: &IndexMap<String, String>, workspaces_dir: &str) -> Vec<ApprovalPreviewSection> {
    let config = node.config.config_value();
    let extras = node_extras(node, workspaces_dir);
    match node.node_type() {
        WorkflowNodeType::Code => {
            let mut sections = vec![code(node_title(node, "Code"), "javascript", text_or(&config, "source", ""))];
            if !extras.is_empty() {
                sections.push(fields(node_title(node, "Code"), extras));
            }
            sections
        }
        WorkflowNodeType::Shell => {
            let label = format!("Shell ({})", text_or(&config, "shell", "bash"));
            let mut sections = vec![code(node_title(node, &label), "bash", text_or(&config, "script", ""))];
            let mut rows = key_value_rows("env", config.get("env"));
            rows.extend(extras);
            if !rows.is_empty() {
                sections.push(fields(node_title(node, "Shell environment"), rows));
            }
            sections
        }
        WorkflowNodeType::Http => {
            let mut rows = vec![row("Request", format!("{} {}", text_or(&config, "method", "GET"), text_or(&config, "url", "")))];
            rows.extend(key_value_rows("Header", config.get("headers")));
            rows.extend(key_value_rows("Query", config.get("query")));
            rows.extend(extras);
            let mut sections = vec![fields(node_title(node, "HTTP"), rows)];
            if let Some(body) = config.get("body").filter(|body| body.is_object()) {
                let kind = text_of(body, "kind");
                let text = if kind == "form" {
                    let pairs: Vec<String> =
                        records(body.get("fields")).map(|field| format!("{}={}", text_or(field, "name", ""), text_or(field, "value", ""))).collect();
                    pairs.join("\n")
                } else {
                    text_or(body, "value", "")
                };
                sections.push(code(node_title(node, &format!("HTTP body ({kind})")), if kind == "json" { "json" } else { "text" }, text));
            }
            sections
        }
        WorkflowNodeType::Agent => agent_sections(node, &config, extras, prompts, profiles),
        WorkflowNodeType::Note => vec![titled_text(node_title(node, "Note"), text_or(&config, "text", ""))],
        other => {
            let mut sections = vec![code(node_title(node, other.as_str()), "json", pretty(&config))];
            if !extras.is_empty() {
                sections.push(fields(node_title(node, other.as_str()), extras));
            }
            sections
        }
    }
}

/// Every trigger, one line each. Reads `workflow.nodes` only.
pub fn trigger_section(workflow: &Workflow) -> ApprovalPreviewSection {
    let line = |node: &WorkflowNode| {
        let git = match &node.config {
            WorkflowNodeConfig::TriggerGit(TriggerGitConfig { repo: GitRepoRef::Url { url, account_id, .. }, .. }) => {
                let account = json::non_empty(account_id.as_deref()).map(|id| format!(", git account {id}")).unwrap_or_default();
                format!(" (repo {url}{account})")
            }
            _ => String::new(),
        };
        format!("{}{}: {}{git}", node.name, disabled_mark(node), trigger_summary_text(node, &TriggerSummaryOptions::default()))
    };
    let lines: Vec<String> = workflow.nodes.iter().filter(|node| is_trigger_type(node.node_type())).map(line).collect();
    let none = "No trigger: it runs only when started by hand or by another workflow.";
    titled_text("Triggers", if lines.is_empty() { none.to_owned() } else { lines.join("\n") })
}

/// Every edge in block names: "HasTickets (true) → FixTickets", `(success)` left implicit. Reads `nodes` and `edges` only.
pub fn connections_of(workflow: &Workflow) -> Vec<String> {
    let names = workflow.nodes.iter().map(|node| (node.id.as_str(), node.name.as_str())).collect();
    workflow.edges.iter().map(|edge| connection_text(&names, edge)).collect()
}

/// One edge in block names (`names`: block id → name); a loop edge says so with its settings: "Review (outcome:changes) ↺ Fix (loop: at
/// most 3, same chat)".
pub fn connection_text(names: &IndexMap<&str, &str>, edge: &WorkflowEdge) -> String {
    let name = |id: &str| names.get(id).copied().unwrap_or(id).to_owned();
    let handle = if edge.source_handle == "success" { String::new() } else { format!(" ({})", edge.source_handle) };
    let (from, to) = (format!("{}{handle}", name(&edge.source)), name(&edge.target));
    match &edge.r#loop {
        None => format!("{from} → {to}"),
        Some(settings) => {
            let chat = if settings.session == WorkflowLoopSessionMode::New { "new chat" } else { "same chat" };
            let most = if settings.max_loops == NO_LOOP_LIMIT { "undefined".to_owned() } else { settings.max_loops.to_string() };
            format!("{from} ↺ {to} (loop: at most {most}, {chat})")
        }
    }
}

fn settings_rows(workflow: &Workflow) -> Vec<ApprovalPreviewFieldRow> {
    let settings = &workflow.settings;
    let mut rows = vec![
        if workflow.enabled { flagged_row("Enabled", "yes — schedule and git triggers fire") } else { row("Enabled", "no") },
        row("Overlap", format!("{}, at most {} at once", settings.overlap, settings.max_concurrent)),
        row("Time zone", &settings.timezone),
    ];
    if let Some(minutes) = settings.run_timeout_minutes {
        rows.push(row("Run timeout", format!("{} min", num::to_string(minutes))));
    }
    if let Some(description) = json::non_empty(workflow.description.as_deref()) {
        rows.push(row("Description", description));
    }
    rows
}

/// The validation problems of a card; none, no section.
pub fn problem_sections(problems: &[WorkflowProblem]) -> Vec<ApprovalPreviewSection> {
    if problems.is_empty() {
        return vec![];
    }
    let sorted = sorted_problems(problems);
    let errors = sorted.iter().filter(|problem| problem.severity == WorkflowProblemSeverity::Error).count();
    let summary = if errors > 0 {
        format!("{errors} validation error(s): it cannot be enabled until they are fixed.")
    } else {
        format!("{} validation warning(s).", sorted.len())
    };
    let lines: Vec<String> = sorted.iter().map(problem_line).collect();
    vec![caution(summary), titled_text("Validation problems", lines.join("\n"))]
}

/// The whole definition, complete: settings, triggers, every block (`only`: those in full, the rest named as unchanged), connections.
pub fn definition_sections(
    workflow: &Workflow,
    prompts: &ReferencedPrompts,
    profiles: &IndexMap<String, String>,
    workspaces_dir: &str,
    only: Option<&IndexSet<String>>,
) -> Vec<ApprovalPreviewSection> {
    let mut sections = vec![trigger_section(workflow)];
    let mut unchanged: Vec<String> = vec![];
    for node in &workflow.nodes {
        let node_type = node.node_type();
        if is_trigger_type(node_type) && node_type != WorkflowNodeType::TriggerGit {
            continue;
        }
        if only.is_some_and(|only| !only.contains(&node.id)) {
            unchanged.push(format!("{node_type} · {}{}", node.name, disabled_mark(node)));
            continue;
        }
        sections.extend(block_sections(node, prompts, profiles, workspaces_dir));
    }
    if !unchanged.is_empty() {
        sections.push(titled_text("Unchanged blocks", unchanged.join("\n")));
    }
    let connections = connections_of(workflow);
    sections.push(titled_text("Connections", if connections.is_empty() { "none".to_owned() } else { connections.join("\n") }));
    sections
}

/// A workflow's name, project and settings. `title`: `None` is "Workflow".
pub fn workflow_fields(workflow: &Workflow, workspaces_dir: &str, title: Option<&str>) -> ApprovalPreviewSection {
    let mut rows = vec![row("Name", &workflow.name), row("Project", workflow_project_label(&workflow.project, workspaces_dir))];
    rows.extend(settings_rows(workflow));
    fields(title.unwrap_or("Workflow"), rows)
}

// Graph diff (update cards)

/// What [`graph_diff`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphDiff {
    /// Block ids added or whose content changed (their full content goes on the card).
    pub touched: IndexSet<String>,
    /// The first is always the `changes` section.
    pub sections: Vec<ApprovalPreviewSection>,
}

/// A node without its canvas position (moving a block changes nothing that runs).
fn comparable(node: &WorkflowNode) -> Map<String, Value> {
    let Value::Object(mut fields) = json::to_value(node) else { return Map::new() };
    json::delete(&mut fields, "position");
    fields
}

/// `JSON.stringify(a) === JSON.stringify(b)`.
fn same<T: Serialize + ?Sized>(a: &T, b: &T) -> bool {
    json::stringify(a) == json::stringify(b)
}

/// The keys whose values differ, `before`'s first.
fn changed_keys<'a>(before: &'a Map<String, Value>, after: &'a Map<String, Value>) -> Vec<&'a str> {
    let keys: IndexSet<&str> = before.keys().chain(after.keys()).map(String::as_str).collect();
    let differs = |key: &&str| match (before.get(*key), after.get(*key)) {
        (Some(a), Some(b)) => !same(a, b),
        (a, b) => a.is_some() != b.is_some(),
    };
    keys.into_iter().filter(differs).collect()
}

/// What changed in a block: top-level fields, and config keys one level deep.
fn changed_fields(before: &WorkflowNode, after: &WorkflowNode) -> Vec<String> {
    let (a, b) = (comparable(before), comparable(after));
    let fields = changed_keys(&a, &b).into_iter().flat_map(|key| match (a.get(key), b.get(key)) {
        (Some(Value::Object(a)), Some(Value::Object(b))) if key == "config" => changed_keys(a, b).into_iter().map(|sub| format!("config.{sub}")).collect(),
        _ => vec![key.to_owned()],
    });
    fields.collect()
}

/// A minimal unified diff of two texts: the common head and tail kept as context, the middle as one hunk. Exact (applying it gives
/// `after`), linear, and never cut.
fn unified_diff(before: &str, after: &str) -> String {
    const CONTEXT: usize = 3;
    let (a, b): (Vec<&str>, Vec<&str>) = (before.split('\n').collect(), after.split('\n').collect());
    let head = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    if head == a.len() && head == b.len() {
        return String::new();
    }
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let start = head.saturating_sub(CONTEXT);
    let (a_end, b_end) = (a.len() - tail, b.len() - tail);
    let after_ = tail.min(CONTEXT);
    let mut lines = vec![format!("@@ -{},{} +{},{} @@", start + 1, a_end + after_ - start, start + 1, b_end + after_ - start)];
    lines.extend(a[start..head].iter().map(|line| format!(" {line}")));
    lines.extend(a[head..a_end].iter().map(|line| format!("-{line}")));
    lines.extend(b[head..b_end].iter().map(|line| format!("+{line}")));
    lines.extend(a[a_end..a_end + after_].iter().map(|line| format!(" {line}")));
    lines.join("\n")
}

fn change(label: impl Into<String>, change: ApprovalPreviewChangeKind, detail: Option<String>) -> ApprovalPreviewChange {
    ApprovalPreviewChange { label: label.into(), change, detail }
}

/// The graph diff of an edit: blocks, connections, settings, project, name, enabled, pinned data.
pub fn graph_diff(before: &Workflow, after: &Workflow, workspaces_dir: &str) -> GraphDiff {
    use ApprovalPreviewChangeKind::{Added, Changed, Removed};
    let mut items: Vec<ApprovalPreviewChange> = vec![];
    let mut diffs: Vec<ApprovalPreviewSection> = vec![];
    let mut touched: IndexSet<String> = IndexSet::new();
    let by_id = |workflow: &'_ Workflow| -> HashMap<String, WorkflowNode> { workflow.nodes.iter().map(|node| (node.id.clone(), node.clone())).collect() };
    let (before_by_id, after_by_id) = (by_id(before), by_id(after));
    for node in &after.nodes {
        let Some(old) = before_by_id.get(&node.id) else {
            items.push(change(format!("{} · {}", node.node_type(), node.name), Added, None));
            touched.insert(node.id.clone());
            continue;
        };
        let fields = changed_fields(old, node);
        if fields.is_empty() {
            continue;
        }
        let name = if old.name == node.name { node.name.clone() } else { format!("{} → {}", old.name, node.name) };
        items.push(change(format!("{} · {name}", node.node_type()), Changed, Some(fields.join(", "))));
        touched.insert(node.id.clone());
        let block_diff = unified_diff(&pretty(&comparable(old)), &pretty(&comparable(node)));
        if !block_diff.is_empty() {
            diffs.push(diff(format!("Block {}", node.name), block_diff));
        }
    }
    for node in &before.nodes {
        if !after_by_id.contains_key(&node.id) {
            items.push(change(format!("{} · {}", node.node_type(), node.name), Removed, None));
        }
    }
    // What can now run differently is part of the change: an added edge's target and everything downstream of it, every block whose
    // reachability from a trigger changed, and everything downstream of a block whose routing (if/switch) or enabled state changed.
    let with_downstream = |touched: &mut IndexSet<String>, id: &str| {
        if after_by_id.contains_key(id) {
            touched.insert(id.to_owned());
            touched.extend(downstream_of(after, id));
        }
    };
    let (reach_before, reach_after) = (reachable_from_triggers(before), reachable_from_triggers(after));
    for node in &after.nodes {
        if reach_before.contains(&node.id) != reach_after.contains(&node.id) {
            touched.insert(node.id.clone());
        }
        let Some(old) = before_by_id.get(&node.id) else { continue };
        let routes = matches!(node.node_type(), WorkflowNodeType::If | WorkflowNodeType::Switch) || old.disabled != node.disabled;
        if routes && !changed_fields(old, node).is_empty() {
            with_downstream(&mut touched, &node.id);
        }
    }
    // Connections by block ids (a renamed block keeps its connections), labelled with names; and each one's loop settings.
    let edge_key = |edge: &WorkflowEdge| format!("{}|{}|{}", edge.source, edge.source_handle, edge.target);
    let edges_of = |workflow: &Workflow| -> IndexMap<String, (String, String)> {
        let labels = connections_of(workflow);
        workflow.edges.iter().zip(labels).map(|(edge, label)| (edge_key(edge), (label, json::stringify(&edge.r#loop)))).collect()
    };
    let target_of = |key: &str| key.split('|').nth(2).unwrap_or_default().to_owned();
    let (edges_before, edges_after) = (edges_of(before), edges_of(after));
    for (key, (label, _)) in &edges_after {
        if !edges_before.contains_key(key) {
            items.push(change(format!("connection {label}"), Added, None));
            with_downstream(&mut touched, &target_of(key));
        }
    }
    for (key, (label, settings)) in &edges_before {
        match edges_after.get(key) {
            None => items.push(change(format!("connection {label}"), Removed, None)),
            // Same blocks and output, other loop settings (set_loop): what the loop runs again is part of the change.
            Some((now, settings_now)) if settings != settings_now => {
                items.push(change(format!("connection {now}"), Changed, Some(format!("was {label}"))));
                with_downstream(&mut touched, &target_of(key));
            }
            Some(_) => {}
        }
    }
    if !same(&before.project, &after.project) {
        let (from, to) = (workflow_project_label(&before.project, workspaces_dir), workflow_project_label(&after.project, workspaces_dir));
        items.push(change("project", Changed, Some(format!("{from} → {to}"))));
    }
    if !same(&before.settings, &after.settings) {
        items.push(change("settings", Changed, None));
        diffs.push(diff("Settings", unified_diff(&pretty(&before.settings), &pretty(&after.settings))));
    }
    if before.name != after.name {
        items.push(change("name", Changed, Some(format!("{} → {}", before.name, after.name))));
    }
    if before.description.as_deref().unwrap_or_default() != after.description.as_deref().unwrap_or_default() {
        items.push(change("description", Changed, None));
    }
    if before.enabled != after.enabled {
        items.push(change(if after.enabled { "enabled (triggers fire)" } else { "disabled" }, Changed, None));
    }
    let none = Map::new();
    if !same(before.pinned.as_ref().unwrap_or(&none), after.pinned.as_ref().unwrap_or(&none)) {
        items.push(change("pinned test data", Changed, None));
    }
    if items.is_empty() {
        items.push(change("nothing that runs", Changed, None));
    }
    let mut sections = vec![ApprovalPreviewSection::Changes { title: "Changes".to_owned(), items }];
    sections.extend(diffs);
    GraphDiff { touched, sections }
}

#[cfg(test)]
#[path = "workflow_preview_test.rs"]
mod workflow_preview_test;
