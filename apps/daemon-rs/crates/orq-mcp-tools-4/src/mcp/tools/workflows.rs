//! Port of apps/daemon/src/mcp/tools/workflows.ts
//!
//! Catalog family module `workflows` (Workflows) (unified MCP design 2026-10-15 §4 rows 26–37, §4.1
//! "Workflows", §7, D-22, D-25). Automated workflows through the MCP
//! (docs/superpowers/specs/2026-09-28-automated-workflows-design.md §8.3).
//!
//! Every tool is an in-process client of the daemon's workflow routes (`workflow_routes`), through DaemonApi only. The waits ride
//! the bus (`workflowRun.*` on the "workflows" channel) with a periodic re-read as the safety net, never a sleep. Every result is
//! bounded below the 60 000-byte cap by the tool itself and says what it cut.
//!
//! For chat callers (the executor's gate, `../gate/policy.rs`): reads (`list_workflows`, `get_workflow`, `get_workflow_runs`, …)
//! claim the workflow's HOME project; every change — create, update (enable/disable included), delete, run, a secret — is Admin and
//! claims the workflow's whole project UNION (`./workflow_preview.rs`), so any member other than the caller's own project makes the
//! card ungrantable. The card's preview is complete (§7.1) and pins the workflow revision and the shown prompt bodies (§7.2): `run`
//! re-verifies them (`PREVIEW_STALE`). `set_workflow_secret` takes no value from a chat caller: the user types it into the card.
//! External callers are full trust (no card); their behaviour is the pre-catalog tools' except where §4/§11 changed it.
use super::workflows_guide::WORKFLOW_AUTHORING_GUIDE;
use super::{caution, fields, object, object_of, row, set, spread, titled_text, tool_error, with_body, with_query};
use futures::future::select;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AdminFamily, ApprovalPreviewFieldRow, ApprovalPreviewFieldState, ApprovalPreviewSection, ApprovalPreviewWarningLevel, EXPRESSION_PREVIEW_LIMITS,
    GATE_NOT_DECIDER_MESSAGE, PatchEnvironment, TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES, ToolApprovalSecretField, ToolsetId, ValidateWorkflowInputOptions,
    WORKFLOW_LIMITS, WORKFLOW_NODE_NAME_PATTERN, WORKFLOWS_CHANNEL, Workflow, WorkflowInputDecl, WorkflowMembers, WorkflowNode, WorkflowNodeType,
    WorkflowPatchError, WorkflowProblem, WorkflowProblemSeverity, WorkflowProject, WorkflowRunStatus, apply_workflow_patch, approval_preview_bytes,
    create_workflow_from_request, is_run_active, saved_prompt_ids_of, validate_workflow_input, workflow_routes, workflow_run_inputs,
};
use orq_config_3::config_pkg::{WORKFLOW_SECRET_MAX_VALUE_BYTES, WORKFLOW_SECRET_NAME_PATTERN};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, fit_json_bytes, json_bytes, result_bytes, whole_utf8_length};
use orq_mcp_2::mcp::addressing::resolve_project;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, DESTRUCTIVE, MUTATING, MUTATING_IDEMPOTENT, OrquesterTool, PerCall, READ_ONLY, ScopeClaim,
    ScopeContext, ScopeReads, ThreadCaller, Tier, ToolArgs, ToolCaller, ToolResultKind, ToolSpec, define_tool,
};
use orq_mcp_tools_2::mcp::tools::workflow_preview::{
    CallerVerb, PassedBy, ReferencedPrompt, ReferencedPrompts, SECRET_USE_NOTE, UnionDefinition, UnionSectionsOptions, VerifyPinsOptions, WorkflowUnion, agent_label,
    caller_parts, callers_pin, changes_secret_use, connection_text, connections_of, definition_sections, expect_workflow_ok, expected_callers,
    frozen_child_mismatch, graph_diff, home_scope, inputs_view, invalid_input_error, passed_phrase, preview_pins, problem_sections, problems_view,
    read_workflow, resolve_saved_prompts, sanitize_problems, union_grant_fields, union_grantable, union_scope, union_sections, validate_definition,
    verify_pins, workflow_callers, workflow_error, workflow_fields, workflow_project_label, workflow_union,
};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::events::Subscription;
use rt::json::{self, Map, Value};
use rt::path::{basename, join};
use rt::time::{monotonic_ms, timeout};
use rt::{Deferred, Regex, Result, buffer, str16};
use serde::Deserialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::pin::pin;
use std::rc::Rc;
use zod::{Schema, z};

/// What a workflow tool plans its result to: the cap less room for `ok()`'s own framing and a few keys added last.
const WORKFLOW_RESULT_BUDGET: i64 = MAX_RESULT_BYTES - 4_000;
/// The shortest a definition's long text is cut to before the whole result is left to `ok()`'s last-resort cut.
const MIN_FIELD_CHARS: i64 = 200;
/// How often a run wait re-reads the run whatever the bus says (the safety net).
const RUN_REREAD_MS: i64 = 10_000;
/// A block output or log window read with get_workflow_runs {runId, nodeId}.
const OUTPUT_WINDOW_BYTES: i64 = 48_000;
/// The longest wait a call may ask for (spec §5.6).
const MAX_WAIT_SECONDS: i64 = 600;

/// Every Admin tool's chat note (spec §7.2). Short: the chat's instruction block already says to batch related changes and not to retry
/// a denial.
const ADMIN_NOTE: &str = "Needs the user's approval.";
/// create/update: a dry run is a read (no card).
const ADMIN_DRY_RUN_NOTE: &str = "Needs the user's approval, except with dryRun.";

const TRUNCATION_NOTE: &str = "Texts listed in truncatedFields were cut to fit the result (they end in \"… [truncated]\"). get_workflow {workflowId, node} shows one block with more room. Never send a cut text back: update_node's set.config replaces only the top-level config keys you send.";
/// Earlier passes kept on a run (spec 2026-11-10 §7.2), newest last; their outputs are not repeated.
const MAX_PASSES_SHOWN: usize = 10;
const OUTPUT_NOTE: &str = "Outputs marked outputTruncated are cut (outputText is the head of their JSON): read one whole with get_workflow_runs {runId, nodeId}.";
const INPUTS_NOTE: &str = "run_workflow's input must be an object of these inputs: required ones present, the rest optional (a default fills an absent one), no other keys.";
const PREVIEW_TRUNCATION_NOTE: &str = "Results listed in truncatedFields were cut to fit (they end in \"… [truncated]\"); preview fewer templates, or a narrower path, to see more.";
/// The card's masked field: the one place a chat caller's secret value comes from (D-11).
const SECRET_FIELD: &str = "value";

fn invalid(message: impl Into<String>) -> rt::Error {
    tool_error("INVALID_ARGUMENT", message)
}

// The daemon's JSON: TS only casts it, so the views read it as it is

fn text<'v>(value: &'v Value, key: &str) -> &'v str {
    json::get_str(value, &[key]).unwrap_or_default()
}

/// `value[key]` when it is truthy.
fn truthy<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.get(key).filter(|value| json::truthy(value))
}

fn truthy_text<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    json::non_empty(json::get_str(value, &[key]))
}

fn list<'v>(value: &'v Value, key: &str) -> &'v [Value] {
    json::get_array(value, &[key]).map_or(&[], Vec::as_slice)
}

/// Copies `keys` of `from` that are there; a key ending in `?` only when its value is truthy.
fn copy(view: &mut Map<String, Value>, from: &Value, keys: &[&str]) {
    for key in keys {
        let (key, found) = match key.strip_suffix('?') {
            Some(key) => (key, truthy(from, key)),
            None => (*key, from.get(*key)),
        };
        if let Some(value) = found {
            view.insert(key.to_owned(), value.clone());
        }
    }
}

/// `{ … }` of `keys` ([`copy`]).
fn pick(from: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut view = Map::new();
    copy(&mut view, from, keys);
    view
}

/// `view[key] = clip_text(from[key], max)` when it is truthy.
fn copy_clipped(view: &mut Map<String, Value>, from: &Value, key: &str, max: i64) {
    if let Some(value) = truthy_text(from, key) {
        set(view, key, clip_text(value, max));
    }
}

fn run_active(run: &Value) -> bool {
    run.get("status").and_then(|status| json::from_ref::<WorkflowRunStatus>(status).ok()).is_some_and(is_run_active)
}

/// `is_gate_waiting` of a gate as it was sent.
fn gate_waiting(gate: &Value) -> bool {
    gate.get("decision").is_none() && json::get_bool(gate, &["cancelled"]) != Some(true) && json::get_bool(gate, &["expired"]) != Some(true)
}

async fn get(api: &dyn DaemonApi, path: &str) -> Result<DaemonResponse> {
    api.request(DaemonMethod::Get, path, DaemonRequestOptions::default()).await
}

/// The body of a successful GET, or the workflow error.
async fn read(api: &dyn DaemonApi, path: &str, options: DaemonRequestOptions) -> Result<Value> {
    expect_workflow_ok(api.request(DaemonMethod::Get, path, options).await?)
}

/// `opts` with the given query, only when there is one.
fn query_of(query: Map<String, Value>) -> DaemonRequestOptions {
    let query: IndexMap<String, String> = query.into_iter().map(|(key, value)| (key, json::string(&value))).collect();
    DaemonRequestOptions { query: (!query.is_empty()).then_some(query), ..Default::default() }
}

// Scope helpers

/// A read of `metadata` (§5.2: workflow definitions and runs) in the workflow's home.
async fn home_read(ctx: &ScopeContext, project: Option<&WorkflowProject>) -> ScopeClaim {
    ScopeClaim { reads: ScopeReads::Metadata, ..home_scope(&*ctx.api, project).await }
}

/// [`home_read`] of a stored workflow.
async fn workflow_home(ctx: &ScopeContext, workflow_id: &str) -> Result<ScopeClaim> {
    let workflow = read_workflow(&*ctx.api, workflow_id).await?.workflow;
    Ok(home_read(ctx, Some(&workflow.project)).await)
}

/// The caller's own project as a `project` argument, for chat callers that named none.
fn own_project_arg(ctx: &ScopeContext) -> Option<String> {
    let caller = ctx.caller.thread().filter(|caller| !caller.project_path.is_empty() && !caller.workspace.is_empty())?;
    Some(join(&[&ctx.api.workspaces_dir(), &caller.workspace, &basename(&caller.project_path)]))
}

fn run_summary_view(run: &Value) -> Map<String, Value> {
    let mut view = Map::new();
    if let Some(id) = run.get("id") {
        set(&mut view, "runId", id);
    }
    copy(&mut view, run, &["workflowId", "workflowName", "status", "skipReason?"]);
    let trigger = json::get(run, &["trigger", "text"]).filter(|text| !text.is_null()).or_else(|| json::get(run, &["trigger", "kind"]));
    if let Some(trigger) = trigger {
        set(&mut view, "trigger", trigger);
    }
    copy(&mut view, run, &["test?", "queuedAt", "startedAt?", "endedAt?"]);
    if run.get("durationMs").is_some_and(Value::is_number) {
        copy(&mut view, run, &["durationMs"]);
    }
    if let Some(current) = truthy(run, "current") {
        let part = |key| current.get(key).map(json::string).unwrap_or_default();
        set(&mut view, "current", format!("{} ({}/{})", part("name"), part("index"), part("total")));
    }
    copy(&mut view, run, &["pendingGates?", "parked?", "skipDetail?"]);
    copy_clipped(&mut view, run, "error", 500);
    copy(&mut view, run, &["projectPath?", "tempProject?", "retryOf?", "parentRunId?"]);
    view
}

fn workflow_summary_view(workflow: &Value, workspaces_dir: &str) -> Map<String, Value> {
    let mut view = Map::new();
    if let Some(id) = workflow.get("id") {
        set(&mut view, "workflowId", id);
    }
    copy(&mut view, workflow, &["name"]);
    copy_clipped(&mut view, workflow, "description", 300);
    copy(&mut view, workflow, &["enabled", "revision"]);
    if let Some(project) = workflow.get("project").and_then(|project| json::from_ref::<WorkflowProject>(project).ok()) {
        set(&mut view, "project", workflow_project_label(&project, workspaces_dir));
        if let WorkflowProject::Existing { project_path, .. } = &project {
            set(&mut view, "projectPath", project_path);
        }
    }
    let triggers = list(workflow, "triggers");
    let line = |trigger: &Value| {
        let error = truthy_text(trigger, "lastError").map(|error| format!(" · error: {error}")).unwrap_or_default();
        clip_text(&format!("{}{error}", text(trigger, "text")), 300)
    };
    set(&mut view, "triggers", triggers.iter().map(line).collect::<Vec<_>>());
    // What run_workflow's input must hold (the manual trigger's declared inputs, §4).
    let typed = triggers.iter().find(|trigger| text(trigger, "type") == WorkflowNodeType::TriggerManual.as_str() && !list(trigger, "inputs").is_empty());
    if let Some(typed) = typed {
        let inputs: Vec<WorkflowInputDecl> = list(typed, "inputs").iter().filter_map(|input| json::from_ref(input).ok()).collect();
        set(&mut view, "inputs", inputs_view(&inputs));
    }
    copy(&mut view, workflow, &["nodeCount", "errorCount"]);
    if let Some(last) = truthy(workflow, "lastRun") {
        let mut run = Map::new();
        if let Some(id) = last.get("id") {
            set(&mut run, "runId", id);
        }
        copy(&mut run, last, &["status", "endedAt?"]);
        copy_clipped(&mut run, last, "error", 200);
        set(&mut view, "lastRun", run);
    }
    set(&mut view, "activeRuns", list(workflow, "activeRuns").len());
    copy(&mut view, workflow, &["updatedAt"]);
    view
}

/// A copy of `value` with every string longer than `cap` code points cut (and marked); each cut's path in `cut`.
fn cap_strings(value: &Value, cap: i64, path: &str, cut: &mut Vec<String>) -> Value {
    match value {
        Value::String(text) => {
            if str16::len(text) as i64 <= cap {
                return value.clone();
            }
            let clipped = clip_text(text, cap);
            if clipped == *text {
                return value.clone();
            }
            cut.push(path.to_owned());
            format!("{clipped} [truncated]").into()
        }
        Value::Array(items) => items.iter().enumerate().map(|(i, item)| cap_strings(item, cap, &format!("{path}[{i}]"), cut)).collect(),
        Value::Object(record) => record.iter().map(|(k, v)| (k.clone(), cap_strings(v, cap, &format!("{path}.{k}"), cut))).collect(),
        _ => value.clone(),
    }
}

fn longest_string(value: &Value) -> i64 {
    match value {
        Value::String(text) => str16::len(text) as i64,
        Value::Array(items) => items.iter().map(longest_string).max().unwrap_or(0),
        Value::Object(record) => record.values().map(longest_string).max().unwrap_or(0),
        _ => 0,
    }
}

/// Fit `frame(value)` into `budget` bytes by cutting `value`'s long strings to one common length (the longest that fits, found by
/// bisection), so short texts stay whole and the long ones share the room. The paths cut are named.
fn fit_long_strings(value: Value, label: &str, budget: i64, frame: impl Fn(&Value) -> Map<String, Value>) -> (Value, Vec<String>) {
    if result_bytes(&frame(&value)) <= budget {
        return (value, vec![]);
    }
    let fits = |cap| result_bytes(&frame(&cap_strings(&value, cap, label, &mut vec![]))) <= budget;
    let mut lo = MIN_FIELD_CHARS;
    let mut hi = MIN_FIELD_CHARS.max(longest_string(&value));
    if !fits(lo) {
        hi = lo;
    }
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if fits(mid) { lo = mid } else { hi = mid - 1 }
    }
    let mut cut = vec![];
    let value = cap_strings(&value, lo, label, &mut cut);
    (value, cut)
}

/// The cuts as a result names them: at most 50 paths, each short.
fn cut_paths(cut: &[String]) -> Vec<String> {
    cut.iter().take(50).map(|path| clip_text(path, 120)).collect()
}

/// The definition as a result shows it: pinned test outputs summarised when large, long texts cut to fit.
fn definition_view(workflow: &Workflow, extra: Map<String, Value>) -> Map<String, Value> {
    let budget = WORKFLOW_RESULT_BUDGET;
    let mut flags = Map::new();
    let mut shown = object_of(workflow);
    if let Some(pinned) = workflow.pinned.as_ref().filter(|pinned| result_bytes(*pinned) > 4_096) {
        let sizes: Map<String, Value> = pinned.iter().map(|(id, output)| (id.clone(), json!({ "pinnedBytes": result_bytes(output) }))).collect();
        set(&mut shown, "pinned", sizes);
        set(&mut flags, "pinnedOmitted", true);
    }
    let mut head = extra;
    set(&mut head, "connections", connections_of(workflow));
    let framed = |head: &Map<String, Value>, workflow: &Value| {
        let mut view = head.clone();
        view.insert("workflow".into(), workflow.clone());
        spread(&mut view, flags.clone());
        view
    };
    let (shown, cut) = fit_long_strings(shown.into(), "workflow", budget, |v| {
        let mut view = framed(&head, v);
        set(&mut view, "truncatedFields", Vec::<String>::new());
        set(&mut view, "truncationNote", TRUNCATION_NOTE);
        view
    });
    let mut view = framed(&head, &shown);
    if !cut.is_empty() {
        set(&mut view, "truncatedFields", cut_paths(&cut));
        set(&mut view, "truncationNote", TRUNCATION_NOTE);
    }
    // The fitting planned to `budget`; what matters now is ok()'s hard cap (its last-resort cut).
    let hard_room = budget.max(MAX_RESULT_BYTES - 1_000);
    if result_bytes(&view) <= hard_room {
        return view;
    }
    // Even with every long text cut the blocks do not fit (a big workflow): list them as an outline and point at the per-block read,
    // rather than leave the result to ok()'s last-resort byte cut.
    let outline_node = |node: &WorkflowNode| {
        let mut outline = object(json!({ "id": node.id, "name": node.name, "type": node.node_type() }));
        if node.disabled == Some(true) {
            set(&mut outline, "disabled", true);
        }
        outline
    };
    let mut outline = object(shown);
    set(&mut outline, "nodes", workflow.nodes.iter().map(outline_node).collect::<Vec<_>>());
    let outlined = |head: &Map<String, Value>, outline: &Map<String, Value>| {
        let mut view = framed(head, &Value::Object(outline.clone()));
        set(&mut view, "blocksOutlined", true);
        set(
            &mut view,
            "outlineNote",
            "The definition is too big for one result: blocks are listed as {id, name, type}. get_workflow {workflowId, node} reads one block's config.",
        );
        view
    };
    let view = outlined(&head, &outline);
    if result_bytes(&view) <= hard_room {
        return view;
    }
    // Still too big: the edges go too (`connections` keeps them by name while it fits).
    json::delete(&mut outline, "edges");
    let mut view = outlined(&head, &outline);
    set(&mut view, "edgesOmitted", true);
    if result_bytes(&view) > hard_room {
        json::delete(&mut view, "connections");
        set(&mut view, "connectionsOmitted", true);
    }
    view
}

/// `result[key] = rows`, without the last ones while the result is over the budget; says how many went, with `note` inside the
/// budget. Whether any did.
fn fit_rows(result: &mut Map<String, Value>, key: &str, mut rows: Vec<Map<String, Value>>, note: Option<&str>) -> bool {
    set(result, key, &rows);
    let total = rows.len();
    while !rows.is_empty() && result_bytes(result) > WORKFLOW_RESULT_BUDGET {
        rows.pop();
        set(result, key, &rows);
        set(result, "truncated", true);
        set(result, "omitted", total - rows.len());
        if let Some(note) = note {
            set(result, "note", note);
        }
    }
    rows.len() < total
}

// Run views and output fitting

struct OutputSlot {
    /// JSON pointer of the object in the result that holds the output.
    holder: String,
    value: Value,
    /// The daemon already cut this output (its inline preview).
    daemon_truncated: bool,
    /// Where the value goes when it is whole: "output" or "finalOutput".
    key: &'static str,
}

impl OutputSlot {
    /// The holder in `result`, without the value or its text.
    fn cleared<'r>(&self, result: &'r mut Value) -> Option<&'r mut Map<String, Value>> {
        let holder = result.pointer_mut(&self.holder)?.as_object_mut()?;
        json::delete(holder, self.key);
        json::delete(holder, &format!("{}Text", self.key));
        Some(holder)
    }
}

/// Give each slot as much of the budget as the result has left, smallest first (water-filling): an output that fits its share is kept
/// whole as a value; a larger one becomes the head of its JSON text (`<key>Text`) with `outputTruncated`. Whether any was cut.
fn fit_outputs(result: &mut Value, slots: &[OutputSlot], budget: i64) -> bool {
    let daemon_cut = slots.iter().any(|slot| slot.daemon_truncated);
    for slot in slots {
        if let Some(holder) = slot.cleared(result)
            && slot.daemon_truncated
        {
            set(holder, "outputTruncated", true);
        }
    }
    let sizes: Vec<i64> = slots.iter().map(|slot| result_bytes(&slot.value)).collect();
    let mut order: Vec<usize> = (0..slots.len()).collect();
    order.sort_by_key(|&i| sizes[i]);
    let base = result_bytes(result) + slots.len() as i64 * 40;
    let mut available = budget - base;
    for _ in 0..6 {
        let mut cut_any = false;
        let mut left = available.max(0);
        for (rank, &i) in order.iter().enumerate() {
            let slot = &slots[i];
            let Some(holder) = slot.cleared(result) else { continue };
            let share = left / (order.len() - rank) as i64;
            if sizes[i] <= share {
                set(holder, slot.key, &slot.value);
                left -= sizes[i];
            } else {
                let json = json::stringify(&slot.value);
                let fitted = fit_json_bytes(&json, (share - 40).max(0)).text;
                set(holder, &format!("{}Text", slot.key), fitted);
                set(holder, "outputTruncated", true);
                cut_any = true;
                left = (left - json_bytes(fitted) - 40).max(0);
            }
        }
        let over = result_bytes(result) - budget;
        if over <= 0 {
            return cut_any || daemon_cut;
        }
        available -= over + 64;
    }
    for slot in slots {
        if let Some(holder) = slot.cleared(result) {
            set(holder, &format!("{}Text", slot.key), "");
            set(holder, "outputTruncated", true);
        }
    }
    true
}

/// `{ kind, message }` of a block's error.
fn error_view(error: &Value, max: i64) -> Map<String, Value> {
    let mut view = pick(error, &["kind"]);
    set(&mut view, "message", clip_text(text(error, "message"), max));
    view
}

fn block_view(block: &Value) -> Map<String, Value> {
    let mut view = pick(block, &["nodeId", "name", "type", "status", "attempt", "handle?", "startedAt?", "endedAt?"]);
    if let Some(error) = truthy(block, "error") {
        set(&mut view, "error", error_view(error, 2_000));
    }
    let warnings = list(block, "warnings");
    if !warnings.is_empty() {
        let shown: Vec<String> = warnings.iter().take(10).map(|warning| clip_text(warning.as_str().unwrap_or_default(), 300)).collect();
        set(&mut view, "warnings", shown);
        if warnings.len() > 10 {
            set(&mut view, "warningsOmitted", warnings.len() - 10);
        }
    }
    copy_clipped(&mut view, block, "activity", 200);
    copy(&mut view, block, &["sessionId?"]);
    let hops = list(block, "hops");
    if !hops.is_empty() {
        let keys = ["agent", "model", "accountId", "accountLabel?", "sessionId", "via", "startedAt", "endedAt?", "reason?", "resetsAt?"];
        let shown: Vec<_> = hops[hops.len().saturating_sub(12)..].iter().map(|hop| pick(hop, &keys)).collect();
        set(&mut view, "hops", shown);
    }
    if let Some(selection) = truthy(block, "selection") {
        let chosen = truthy(selection, "chosen").map(|chosen| pick(chosen, &["agent", "model", "accountId", "accountLabel?"]));
        let skipped = list(selection, "skipped");
        let skip_view = |skip: &Value| {
            let mut view = pick(skip, &["agent"]);
            if let Some(account) = skip.get("label").filter(|label| !label.is_null()).or_else(|| skip.get("accountId")) {
                set(&mut view, "account", account);
            }
            copy(&mut view, skip, &["why"]);
            set(&mut view, "detail", clip_text(text(skip, "detail"), 120));
            view
        };
        let mut shown = Map::new();
        set(&mut shown, "reason", clip_text(text(selection, "reason"), 300));
        set(&mut shown, "chosen", chosen);
        set(&mut shown, "skipped", skipped.iter().take(10).map(skip_view).collect::<Vec<_>>());
        if skipped.len() > 10 {
            set(&mut shown, "skippedOmitted", skipped.len() - 10);
        }
        copy(&mut shown, selection, &["earliestResetAt?"]);
        set(&mut view, "selection", shown);
    }
    // An agent block with outcomes/outputs (spec 2026-11-10 §5): its latest valid report. Its outputs are not repeated here: they are
    // the block output's `outputs`, which the result budget fits.
    if let Some(report) = truthy(block, "report") {
        let mut shown = pick(report, &["outcome"]);
        set(&mut shown, "summary", clip_text(text(report, "summary"), 2_000));
        copy(&mut shown, report, &["reportedAt"]);
        set(&mut view, "report", shown);
    }
    copy(&mut view, block, &["logs?", "waitingUntil?", "childRunId?", "pinned?"]);
    spread(&mut view, loop_passes_view(block));
    view
}

/// A block's loop fields: its pass, the feedback it got, a session note, and its earlier passes (compact).
fn loop_passes_view(block: &Value) -> Map<String, Value> {
    let mut view = Map::new();
    if json::get_int(block, &["pass"]).is_some_and(|pass| pass > 1) {
        copy(&mut view, block, &["pass"]);
    }
    copy_clipped(&mut view, block, "loopFeedback", 1_000);
    copy_clipped(&mut view, block, "sessionNote", 300);
    let passes = list(block, "passes");
    if passes.is_empty() {
        return view;
    }
    let pass_view = |pass: &Value| {
        let mut view = pick(pass, &["pass", "status", "handle?"]);
        if let Some(error) = truthy(pass, "error") {
            set(&mut view, "error", error_view(error, 300));
        }
        copy(&mut view, pass, &["sessionId?"]);
        if let Some(report) = pass.get("report") {
            copy(&mut view, report, &["outcome?"]);
            copy_clipped(&mut view, report, "summary", 500);
        }
        copy_clipped(&mut view, pass, "loopFeedback", 300);
        copy_clipped(&mut view, pass, "sessionNote", 200);
        copy(&mut view, pass, &["startedAt?", "endedAt?"]);
        view
    };
    let omitted = passes.len().saturating_sub(MAX_PASSES_SHOWN);
    set(&mut view, "passes", passes[omitted..].iter().map(pass_view).collect::<Vec<_>>());
    if omitted > 0 {
        set(&mut view, "passesOmitted", omitted);
    }
    view
}

/// `run.definition?.[key] ?? []`.
fn definition_list<'v>(run: &'v Value, key: &str) -> &'v [Value] {
    run.get("definition").map_or(&[], |definition| list(definition, key))
}

/// The run's loop edges with how often each was taken and its limit (raised ones included).
fn loops_view(run: &Value) -> Vec<Value> {
    let names: HashMap<&str, &str> = definition_list(run, "nodes").iter().map(|node| (text(node, "id"), text(node, "name"))).collect();
    let name = |id: &str| names.get(id).copied().unwrap_or(id).to_owned();
    let view = |edge: &Value| {
        let settings = truthy(edge, "loop")?;
        let id = text(edge, "id");
        let max = json::get_int(run, &["loopLimits", id]).or_else(|| json::get_int(settings, &["maxLoops"]));
        Some(json!({
            "edgeId": id,
            "from": name(text(edge, "source")),
            "handle": edge.get("sourceHandle"),
            "to": name(text(edge, "target")),
            "used": json::get_int(run, &["loopCounters", id]).unwrap_or(0),
            "max": max,
            "session": json::get_str(settings, &["session"]).unwrap_or("continue"),
        }))
    };
    definition_list(run, "edges").iter().filter_map(view).collect()
}

/// `Object.values(run[key] ?? {})`.
fn values<'v>(run: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
    json::get_object(run, &[key]).into_iter().flat_map(Map::values)
}

/// The run's blocks in the definition's order (triggers first as authored), then any the definition no longer names.
fn ordered_blocks(run: &Value) -> Vec<&Value> {
    let mut blocks: IndexMap<&str, &Value> = json::get_object(run, &["blocks"]).into_iter().flatten().map(|(id, block)| (id.as_str(), block)).collect();
    let mut out: Vec<&Value> = definition_list(run, "nodes").iter().filter_map(|node| blocks.shift_remove(text(node, "id"))).collect();
    out.extend(blocks.into_values());
    out
}

/// How long ago, in words ("12 min").
fn age_text(from_iso: &str, now: i64) -> String {
    let minutes = ((now as f64 - rt::date::parse(from_iso)) / 60_000.0).floor().max(0.0) as i64;
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let hours = minutes / 60;
    if hours < 48 { format!("{hours} h") } else { format!("{} d", hours / 24) }
}

const DECIDE_CHOICE: &str = r#""choice": "<id>", "comment": "<why>""#;

/// The exact decide call for a gate (what a decider is told to make).
fn decide_call(gate: &Value, rest: &str) -> String {
    format!(r#"decide_workflow_gate {{"runId": {}, "gateId": {}, {rest}}}"#, json::quote(text(gate, "runId")), json::quote(text(gate, "gateId")))
}

/// A gate, compact (spec 2026-11-10 §8): what it asks, who decides, and how it ended.
fn gate_view(gate: &Value, now: Option<i64>) -> Map<String, Value> {
    let mut view = pick(gate, &["gateId", "runId", "rootRunId?"]);
    if let Some(name) = truthy(gate, "workflowName") {
        set(&mut view, "workflow", name);
    }
    copy(&mut view, gate, &["workflowId", "projectPath?"]);
    if let Some(name) = gate.get("nodeName") {
        set(&mut view, "block", name);
    }
    if text(gate, "source") == "loop_limit" {
        copy(&mut view, gate, &["source"]);
    }
    set(&mut view, "question", clip_text(text(gate, "question"), 400));
    copy_clipped(&mut view, gate, "details", 2_000);
    let choice_view = |choice: &Value| {
        let mut view = pick(choice, &["id"]);
        set(&mut view, "label", clip_text(text(choice, "label"), 120));
        if text(choice, "comment") != "none" {
            copy(&mut view, choice, &["comment"]);
        }
        view
    };
    set(&mut view, "choices", list(gate, "choices").iter().map(choice_view).collect::<Vec<_>>());
    let decider = gate.get("decider").unwrap_or(&Value::Null);
    set(&mut view, "decider", pick(decider, &["kind", "label"]));
    if let Some(decision) = truthy(gate, "decision") {
        let by = decision.get("decidedBy").unwrap_or(&Value::Null);
        let mut shown = pick(decision, &["choice"]);
        copy_clipped(&mut shown, decision, "comment", 1_000);
        for (key, value) in [("by", by.get("label")), ("byKind", by.get("kind")), ("at", decision.get("decidedAt"))] {
            if let Some(value) = value {
                set(&mut shown, key, value);
            }
        }
        set(&mut view, "decision", shown);
    } else if truthy(gate, "cancelled").is_some() {
        set(&mut view, "state", "cancelled");
    } else if truthy(gate, "expired").is_some() {
        set(&mut view, "state", "expired");
    } else {
        let state = if text(gate, "phase") == "agent" {
            format!("waiting: {} decides (the person may decide first)", text(decider, "label"))
        } else {
            "waiting: the person decides".to_owned()
        };
        set(&mut view, "state", state);
        if let Some(deadline) = truthy(gate, "phaseDeadlineAt") {
            set(&mut view, "deadlineAt", deadline);
        }
        if let Some(now) = now {
            set(&mut view, "waitingFor", age_text(text(gate, "openedAt"), now));
        }
    }
    if truthy(gate, "escalated").is_some() {
        let reason = truthy_text(gate, "escalationReason").map(|reason| clip_text(reason, 500));
        set(&mut view, "escalated", reason.map_or(Value::Bool(true), Value::String));
    }
    copy(&mut view, gate, &["test?"]);
    view
}

/// In the order they opened.
fn by_opening(gates: &mut Vec<&Value>) {
    rt::sort::sort_by(gates, |x, y| text(x, "openedAt").cmp(text(y, "openedAt")));
}

/// A whole run: summary, every block with its output fitted to the budget, and the final output. `extra` goes first.
fn run_view(run: &Value, include_outputs: bool, extra: Map<String, Value>) -> Map<String, Value> {
    let blocks = ordered_blocks(run);
    let mut summary = run_summary_view(run);
    // The sub-workflow revisions the run froze as it started (what its Run workflow blocks run).
    if let Some(revisions) = json::get_object(run, &["subWorkflowRevisions"]).filter(|revisions| !revisions.is_empty()) {
        set(&mut summary, "subWorkflowRevisions", revisions);
    }
    let mut result = extra;
    set(&mut result, "run", summary);
    set(&mut result, "blocks", blocks.iter().map(|block| block_view(block)).collect::<Vec<_>>());
    // Gates (spec 2026-11-10 §8): waiting ones and the decisions, opened order.
    let mut gates: Vec<&Value> = values(run, "gates").collect();
    if !gates.is_empty() {
        by_opening(&mut gates);
        set(&mut result, "gates", gates.into_iter().map(|gate| gate_view(gate, None)).collect::<Vec<_>>());
    }
    let loops = loops_view(run);
    if !loops.is_empty() {
        set(&mut result, "loops", loops);
    }
    if !include_outputs {
        return result;
    }
    let block_slot = |(i, block): (usize, &&Value)| {
        Some(OutputSlot {
            holder: format!("/blocks/{i}"),
            value: block.get("output")?.clone(),
            daemon_truncated: json::get_bool(block, &["outputTruncated"]) == Some(true),
            key: "output",
        })
    };
    let mut slots: Vec<OutputSlot> = blocks.iter().enumerate().filter_map(block_slot).collect();
    if let Some(output) = run.get("finalOutput") {
        slots.push(OutputSlot { holder: "/run".to_owned(), value: output.clone(), daemon_truncated: false, key: "finalOutput" });
    }
    let mut result = Value::Object(result);
    let cut = fit_outputs(&mut result, &slots, WORKFLOW_RESULT_BUDGET);
    let mut result = object(result);
    if cut {
        set(&mut result, "outputNote", OUTPUT_NOTE);
    }
    result
}

// Reads

async fn read_run(api: &dyn DaemonApi, run_id: &str) -> Result<Value> {
    let mut body = read(api, &workflow_routes::run_detail(run_id), DaemonRequestOptions::default()).await?;
    Ok(body.get_mut("run").map(Value::take).unwrap_or_default())
}

/// A block of a run by node id, else by name; NODE_NOT_FOUND names the run's blocks.
fn find_block<'r>(run: &'r Value, block: &str) -> Result<&'r Value> {
    let found = json::get(run, &["blocks", block]).or_else(|| values(run, "blocks").find(|b| text(b, "name") == block));
    found.ok_or_else(|| {
        let names: Vec<&str> = values(run, "blocks").map(|b| text(b, "name")).take(40).collect();
        let names = if names.is_empty() { "none yet".to_owned() } else { names.join(", ") };
        let (run, block) = (clip_text(text(run, "id"), MAX_ECHO_CHARS), clip_text(block, MAX_ECHO_CHARS));
        tool_error("NODE_NOT_FOUND", format!("Run {run} has no block \"{block}\". Its blocks: {names}."))
    })
}

/// A node of a definition by id, else by name.
fn find_node<'w>(workflow: &'w Workflow, node: &str) -> Result<&'w WorkflowNode> {
    let nodes = &workflow.nodes;
    nodes.iter().find(|n| n.id == node).or_else(|| nodes.iter().find(|n| n.name == node)).ok_or_else(|| {
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).take(60).collect();
        let names = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
        let (workflow, node) = (clip_text(&workflow.name, MAX_ECHO_CHARS), clip_text(node, MAX_ECHO_CHARS));
        tool_error("NODE_NOT_FOUND", format!("Workflow \"{workflow}\" has no block \"{node}\". Its blocks: {names}."))
    })
}

struct OutputWindow {
    text: String,
    offset: i64,
    total_bytes: i64,
    next_offset: Option<i64>,
}

/// One window of a JSON text by UTF-8 byte offset, cut on a character boundary and sized to fit a result.
fn output_window(json: &str, offset: i64, max_bytes: i64) -> OutputWindow {
    let bytes = json.as_bytes();
    let mut start = (offset.max(0) as usize).min(bytes.len());
    while !json.is_char_boundary(start) {
        start += 1; // never start inside a character
    }
    let raw = &bytes[start..bytes.len().min(start + max_bytes as usize)];
    let window = buffer::to_utf8(&raw[..whole_utf8_length(raw)]);
    // Escapes (quotes, control characters) grow a text inside JSON: shrink until the escaped window fits the room.
    let window = fit_json_bytes(&window, max_bytes).text.to_owned();
    let end = start + window.len();
    OutputWindow { text: window, offset: start as i64, total_bytes: bytes.len() as i64, next_offset: (end < bytes.len()).then_some(end as i64) }
}

// The run wait

#[derive(Default)]
struct RunEnds {
    ended: RefCell<IndexSet<String>>,
    /// Gates (spec 2026-11-10 §6.3) heard opening for a launcher, by their top-level run.
    launcher_gates: RefCell<HashMap<String, Vec<Value>>>,
    wake: RefCell<Option<Deferred<()>>>,
}

impl RunEnds {
    /// A gate state heard (an event, or the safety-net read): kept when it waits for a launcher.
    fn heard(&self, gate: &Value) {
        let (Some(gate_id), Some(run_id)) = (json::get_str(gate, &["gateId"]), json::get_str(gate, &["runId"])) else { return };
        let root = json::get_str(gate, &["rootRunId"]).unwrap_or(run_id);
        let waits = {
            let mut gates = self.launcher_gates.borrow_mut();
            let list = gates.entry(root.to_owned()).or_default();
            list.retain(|known| !(text(known, "runId") == run_id && text(known, "gateId") == gate_id));
            if json::get_str(gate, &["decider", "kind"]) == Some("launcher") && text(gate, "phase") == "agent" && gate_waiting(gate) {
                list.push(gate.clone());
            }
            !list.is_empty()
        };
        if waits {
            self.notify();
        }
    }

    fn notify(&self) {
        let wake = self.wake.take();
        if let Some(wake) = wake {
            wake.resolve(());
        }
    }
}

/// A tap on the bus, opened BEFORE the run is started, so a run that ends before the POST answers is still heard. It records every run
/// the bus says has ended (a `workflowRun.finished`, or an update whose status is no longer active). Dropping it closes it.
struct RunEndTap {
    ends: Rc<RunEnds>,
    subscription: Subscription,
}

impl RunEndTap {
    fn new(api: &dyn DaemonApi) -> Self {
        let ends = Rc::new(RunEnds::default());
        let heard = ends.clone();
        let subscription = api.subscribe(Rc::new(move |event| {
            let finished = event.r#type == "workflowRun.finished";
            if event.channel != WORKFLOWS_CHANNEL || !(finished || event.r#type == "workflowRun.updated") {
                return Ok(());
            }
            let Some(run) = event.payload.get("run").filter(|run| run.is_object()) else { return Ok(()) };
            let Some(run_id) = json::get_str(run, &["id"]) else { return Ok(()) };
            if !finished {
                for gate in list(&event.payload, "gates") {
                    heard.heard(gate);
                }
            }
            if finished || (run.get("status").is_some_and(Value::is_string) && !run_active(run)) {
                heard.ended.borrow_mut().insert(run_id.to_owned());
                heard.notify();
            }
            Ok(())
        }));
        Self { ends, subscription }
    }

    fn heard(&self, gate: &Value) {
        self.ends.heard(gate);
    }

    /// A gate of `run_id`'s tree waiting for the chat `thread_id` (its launcher).
    fn launcher_gate(&self, run_id: &str, thread_id: &str) -> Option<Value> {
        let gates = self.ends.launcher_gates.borrow();
        gates.get(run_id)?.iter().find(|gate| json::get_str(gate, &["decider", "sessionId"]) == Some(thread_id)).cloned()
    }

    fn has_ended(&self, run_id: &str) -> bool {
        self.ends.ended.borrow().contains(run_id)
    }

    /// Resolves on the next end heard, or after `ms`; at once when `ready()` already holds (an end heard mid-read).
    async fn next(&self, ms: f64, signal: &AbortSignal, ready: impl Fn() -> bool) {
        if ready() || signal.aborted() {
            return;
        }
        let wake = Deferred::new();
        self.ends.wake.replace(Some(wake.clone()));
        timeout((ms as i64).max(1), select(pin!(wake.promise()), pin!(signal.wait()))).await;
        self.ends.wake.take();
    }
}

impl Drop for RunEndTap {
    fn drop(&mut self) {
        self.subscription.off();
    }
}

struct RunWait {
    run: Option<Value>,
    ended: bool,
    /// The gate that waits for the caller: it ended the wait.
    gate: Option<Value>,
}

/// Reads the run and, for a launcher, tells the tap every waiting gate of the run's tree (the safety net for them too).
async fn read_tapped(api: &dyn DaemonApi, tap: &RunEndTap, run_id: &str, launcher: Option<&str>) -> Result<Value> {
    let run = read_run(api, run_id).await?;
    if launcher.is_some() && run_active(&run) {
        for gate in values(&run, "gates") {
            tap.heard(gate);
        }
        if json::get_int(&run, &["pendingGates"]).is_some_and(|pending| pending > 0)
            && let Ok(res) = get(api, workflow_routes::GATES).await
            && res.status < 400
        {
            let of_run = |gate: &&Value| text(gate, "runId") == run_id || text(gate, "rootRunId") == run_id;
            for gate in list(&res.body, "gates").iter().filter(of_run) {
                tap.heard(gate);
            }
        }
    }
    Ok(run)
}

/// Wait for `run_id` to end: woken by the bus, re-reading the run every `RUN_REREAD_MS` whatever the bus says. Resolves with the run as
/// last read and whether it ended; a timeout or an abort resolves `ended: false`. The tap stays the caller's.
async fn wait_for_run_end(
    api: &dyn DaemonApi,
    tap: &RunEndTap,
    run_id: &str,
    timeout_ms: i64,
    signal: &AbortSignal,
    launcher: Option<&str>,
) -> Result<RunWait> {
    let started = monotonic_ms();
    let mut next_reread_at = started + RUN_REREAD_MS as f64;
    let mut last: Option<Value> = None;
    // A gate waiting for the caller (the run's launcher): the wait returns at once (spec 2026-11-10 §6.3).
    let launcher_gate = || launcher.and_then(|launcher| tap.launcher_gate(run_id, launcher));
    // A heard end is acted on once: when the read still says active (it raced the write), the schedule decides.
    let mut heard_handled = false;
    loop {
        if signal.aborted() {
            return Ok(RunWait { run: last, ended: false, gate: None });
        }
        if let Some(gate) = launcher_gate() {
            // A failed read keeps the last known state.
            let run = read_tapped(api, tap, run_id, launcher).await.ok().or(last);
            return Ok(RunWait { run, ended: false, gate: Some(gate) });
        }
        let heard = tap.has_ended(run_id) && !heard_handled;
        if heard || monotonic_ms() >= next_reread_at {
            heard_handled |= heard;
            next_reread_at = monotonic_ms() + RUN_REREAD_MS as f64;
            let run = read_tapped(api, tap, run_id, launcher).await?;
            let ended = !run_active(&run);
            last = Some(run);
            if ended {
                return Ok(RunWait { run: last, ended, gate: None });
            }
            if launcher_gate().is_some() {
                continue;
            }
        }
        let left = timeout_ms as f64 - (monotonic_ms() - started);
        if left <= 0.0 {
            // Timed out: one last read, so the answer says where the run is; a failed one keeps the last known state.
            if !heard && let Ok(run) = read_tapped(api, tap, run_id, launcher).await {
                let ended = !run_active(&run);
                return Ok(RunWait { run: Some(run), ended, gate: None });
            }
            return Ok(RunWait { run: last, ended: false, gate: None });
        }
        let ready = || (tap.has_ended(run_id) && !heard_handled) || launcher_gate().is_some();
        tap.next(left.min((next_reread_at - monotonic_ms()).max(0.0)), signal, ready).await;
    }
}

// Input schemas: a fresh instance per use (a shared one is advertised as a long `$ref` path)

fn workflow_id_arg() -> Schema {
    z::string().min(1).describe("The workflow's id (list_workflows).")
}

fn reason_arg() -> Schema {
    z::string().max(300).optional().describe("Why, in a sentence: shown on the approval card.")
}

fn dry_run_arg() -> Schema {
    z::boolean().default(false).describe("Only validate (returns the problems); nothing is saved.")
}

/// A block by id or name.
fn node_ref() -> Schema {
    z::string().min(1)
}

fn node_name() -> Schema {
    z::string().regex(&WORKFLOW_NODE_NAME_PATTERN).message("a block name is a letter, then letters, digits or _ (at most 40)")
}

/// A block as an author sends it. Its keys are checked here (a typo is refused), but the values of `type`, `position` and `retry` are
/// left to the daemon's own add (`Patcher::add_node` in `api_pkg/workflows/patch.rs`, which the create and patch routes and this tool's
/// local replay all run): it refuses an unknown type by listing the types and checks the rest against the stored block schema.
/// Advertising them in full would repeat list_workflow_block_types' contract in every create and edit.
fn node_input_schema() -> Schema {
    z::object([
        ("id", z::string().min(1).optional()),
        ("type", z::string().min(1).describe("A type from list_workflow_block_types.")),
        ("name", node_name().optional().describe("Minted when omitted.")),
        ("config", z::record_of(z::unknown()).optional().describe("Merged over the type's defaults.")),
        ("position", z::unknown().optional().describe("{x, y}; omit to auto-layout.")),
        ("disabled", z::boolean().optional()),
        ("notes", z::string().optional()),
        ("retry", z::unknown().optional().describe("{maxTries 1–10, delaySeconds 0–3600}")),
        ("timeoutMinutes", z::number().positive().optional()),
        ("projectOverride", z::string().min(1).optional()),
    ])
    .strict()
}

fn project_arg_schema() -> Schema {
    let source = z::discriminated_union(
        "kind",
        [
            z::object([("kind", z::literal("empty"))]).strict(),
            z::object([("kind", z::literal("clone")), ("url", z::string().min(1)), ("ref", z::string().min(1).optional())]).strict(),
        ],
    );
    z::discriminated_union(
        "kind",
        [
            z::object([("kind", z::literal("existing")), ("project", z::string().min(1))]).strict(),
            z::object([("kind", z::literal("temp")), ("workspace", z::string().min(1)), ("source", source)]).strict(),
        ],
    )
}

fn settings_schema() -> Schema {
    z::object([
        ("overlap", z::enum_(["skip", "queue", "parallel"]).optional()),
        ("maxConcurrent", z::number().int().min(1).max(8).optional()),
        ("timezone", z::string().min(1).optional()),
        ("runTimeoutMinutes", z::number().positive().optional()),
        ("notify", z::object([("onFailure", z::boolean().optional()), ("onSuccess", z::boolean().optional())]).strict().optional()),
        ("keepFailedTempDays", z::number().int().min(0).max(30).optional()),
    ])
    .strict()
}

/// A loop edge's settings (spec 2026-11-10 §7.1).
fn loop_arg() -> Schema {
    z::object([
        ("maxLoops", z::number().int().min(WORKFLOW_LIMITS.loops.min).max(WORKFLOW_LIMITS.loops.max)),
        ("session", z::enum_(["continue", "new"]).optional()),
    ])
    .strict()
}

fn op_schema() -> Schema {
    let handle = || z::string().min(1).optional();
    let op = |name: &str, fields: Vec<(&str, Schema)>| {
        let mut shape = vec![("op", z::literal(name))];
        shape.extend(fields);
        z::object(shape).strict()
    };
    z::discriminated_union(
        "op",
        [
            op("add_node", vec![("node", node_input_schema())]),
            op("update_node", vec![("node", node_ref()), ("set", z::record_of(z::unknown()))]),
            op("remove_node", vec![("node", node_ref())]),
            op("rename_node", vec![("node", node_ref()), ("to", node_name())]),
            op(
                "connect",
                vec![
                    ("source", node_ref()),
                    ("sourceHandle", handle()),
                    ("target", node_ref()),
                    ("loop", loop_arg().optional().describe("A loop edge back to an earlier block (session default continue).")),
                ],
            ),
            op("set_loop", vec![("edgeId", z::string().min(1)), ("loop", loop_arg().nullable().describe("null: an ordinary edge again."))]),
            op(
                "disconnect",
                vec![
                    ("edgeId", z::string().min(1).optional()),
                    ("source", node_ref().optional()),
                    ("sourceHandle", handle()),
                    ("target", node_ref().optional()),
                ],
            ),
            op("set_settings", vec![("settings", settings_schema())]),
            op("set_project", vec![("project", project_arg_schema())]),
            op("set_enabled", vec![("enabled", z::boolean())]),
            op(
                "set_name",
                vec![("name", z::string().min(1).max(WORKFLOW_LIMITS.max_name_length)), ("description", z::string().nullable().optional())],
            ),
            op("set_pinned", vec![("node", node_ref()), ("output", z::unknown())]),
        ],
    )
}

/// The daemon's workflow project for an MCP project argument: an existing project resolved exactly as every tool does.
async fn to_workflow_project(api: &dyn DaemonApi, project: &Value, caller: &ToolCaller) -> Result<Value> {
    if text(project, "kind") != "existing" {
        return Ok(project.clone());
    }
    let path = resolve_project(api, text(project, "project"), caller.thread()).await?.path;
    Ok(json!({ "kind": "existing", "projectPath": path }))
}

/// `{ ...record, projectOverride: <resolved> }`, when it is a text.
async fn with_resolved_override(api: &dyn DaemonApi, record: &Value, caller: &ToolCaller) -> Result<Value> {
    let mut record = record.clone();
    if let Some(project) = json::get_str(&record, &["projectOverride"]) {
        record["projectOverride"] = resolve_project(api, project, caller.thread()).await?.path.into();
    }
    Ok(record)
}

/// The ops as the daemon takes them: every project a caller names resolved (`set_project`, an added block's `projectOverride`, and one an
/// `update_node` sets), PROJECT_NOT_FOUND before anything.
async fn convert_ops(api: &dyn DaemonApi, raw: &[Value], caller: &ToolCaller) -> Result<Vec<Value>> {
    let mut ops = vec![];
    for op in raw {
        let mut op = op.clone();
        match text(&op, "op") {
            "set_project" => op["project"] = to_workflow_project(api, &op["project"], caller).await?,
            "add_node" => op["node"] = with_resolved_override(api, &op["node"], caller).await?,
            "update_node" => op["set"] = with_resolved_override(api, &op["set"], caller).await?,
            "disconnect" if op.get("edgeId").is_none() && (op.get("source").is_none() || op.get("target").is_none()) => {
                let index = ops.len();
                return Err(invalid(format!(
                    "ops[{index}] (disconnect): name the connection by edgeId, or by source and target (sourceHandle optional)."
                )));
            }
            _ => {}
        }
        ops.push(op);
    }
    Ok(ops)
}

// Local replays: what a create or an edit WOULD save (the daemon's own pure functions)

/// Ids minted by a local replay (`<prefix>-1`, …): never saved.
fn replay_env(prefix: &'static str, now: Date) -> PatchEnvironment {
    let minted = Cell::new(0);
    let mint = move || {
        minted.set(minted.get() + 1);
        format!("{prefix}-{}", minted.get())
    };
    PatchEnvironment::at(mint, now)
}

/// The refusal of the pure patch functions; any other error is thrown on.
fn patch_refusal(error: rt::Error) -> Result<WorkflowPatchError> {
    match error.downcast_ref::<WorkflowPatchError>() {
        Some(refusal) => Ok(refusal.clone()),
        None => Err(error),
    }
}

/// What a definition's blocks name, read from blocks no schema has read.
fn raw_members<'v>(nodes: impl Iterator<Item = &'v Value>) -> WorkflowMembers {
    let mut members = WorkflowMembers::default();
    for node in nodes {
        members.projects.extend(truthy_text(node, "projectOverride").map(str::to_owned));
        if text(node, "type") == WorkflowNodeType::Workflow.as_str() {
            let child = json::get_str(node, &["config", "workflowId"]);
            members.child_ids.extend(json::non_empty(child).map(str::to_owned));
        }
    }
    members
}

/// `{ project, nodes }` of an argument, as the union reads it.
fn raw_definition<'v>(project: Option<&Value>, nodes: impl Iterator<Item = &'v Value>) -> UnionDefinition {
    let project = project.and_then(|project| json::from_ref::<WorkflowProject>(project).ok());
    let mut definition = UnionDefinition::new(project.as_ref(), &[]);
    let members = raw_members(nodes);
    definition.members.projects.extend(members.projects);
    definition.members.child_ids.extend(members.child_ids);
    definition
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateArgs {
    name: String,
    description: Option<String>,
    project: Value,
    settings: Option<Map<String, Value>>,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    enabled: bool,
    dry_run: bool,
}

struct CreatePlan {
    request: Value,
    /// The definition the create would save (ids are placeholders), or why it cannot apply.
    draft: std::result::Result<Workflow, ToolError>,
}

async fn plan_create(args: &CreateArgs, ctx: &ScopeContext) -> Result<CreatePlan> {
    let api = &*ctx.api;
    let project = to_workflow_project(api, &args.project, &ctx.caller).await?;
    let nodes = rt::promise::finish_all(args.nodes.iter().map(|node| with_resolved_override(api, node, &ctx.caller))).await?;
    let mut request = object(json!({ "name": args.name }));
    if let Some(description) = &args.description {
        set(&mut request, "description", description);
    }
    set(&mut request, "enabled", args.enabled);
    set(&mut request, "project", project);
    let mut settings = args.settings.clone().unwrap_or_default();
    if !settings.contains_key("timezone") {
        // The daemon host's own zone: what a schedule means when the caller names none.
        let zone = rt::intl::local_time_zone();
        set(&mut settings, "timezone", if zone.is_empty() { "UTC" } else { &zone });
    }
    set(&mut request, "settings", settings);
    // Positions are the canvas's business: lay every block out unless the caller placed some itself.
    let placed = nodes.iter().any(|node| node.get("position").is_some());
    set(&mut request, "nodes", nodes);
    set(&mut request, "edges", &args.edges);
    set(&mut request, "autoLayout", !placed);
    let request = Value::Object(request);
    let draft = match create_workflow_from_request(&request, &replay_env("draft", Date::from_ms((ctx.now)()))) {
        Ok(draft) => Ok(draft),
        Err(error) => {
            let refusal = patch_refusal(error)?;
            let detail = object(json!({ "opIndex": refusal.op_index }));
            let error = ToolError::with_detail("INVALID_WORKFLOW", format!("Item {}: {}.", refusal.op_index, refusal.message), detail);
            Err(indexed_create_error(error, args.nodes.len()))
        }
    };
    Ok(CreatePlan { request, draft })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateArgs {
    workflow_id: String,
    #[serde(with = "rt::serde_ext::int")]
    revision: i64,
    ops: Vec<Value>,
    dry_run: bool,
}

struct UpdatePlan {
    current: Workflow,
    ops: Vec<Value>,
    /// The definition the edit would save, or why it cannot apply.
    after: std::result::Result<Workflow, ToolError>,
}

async fn plan_update(args: &UpdateArgs, ctx: &ScopeContext) -> Result<UpdatePlan> {
    let api = &*ctx.api;
    let ops = convert_ops(api, &args.ops, &ctx.caller).await?;
    let current = read_workflow(api, &args.workflow_id).await?.workflow;
    if current.revision != args.revision {
        let error = revision_conflict(current.revision, args.revision);
        return Ok(UpdatePlan { current, ops, after: Err(error) });
    }
    let after = match apply_workflow_patch(&current, &json::to_value(&ops), &replay_env("draft", Date::from_ms((ctx.now)()))) {
        Ok(after) => {
            Ok(Workflow { id: current.id.clone(), revision: current.revision + 1, created_at: current.created_at.clone(), ..after })
        }
        Err(error) => {
            let WorkflowPatchError { op_index: index, message } = patch_refusal(error)?;
            let op = ops.get(index).and_then(|op| json::get_str(op, &["op"])).unwrap_or("op");
            let detail = object(json!({ "opIndex": index, "op": op }));
            Err(ToolError::with_detail("INVALID_WORKFLOW", format!("ops[{index}] ({op}) failed: {message}. Nothing was saved."), detail))
        }
    };
    Ok(UpdatePlan { current, ops, after })
}

/// A refusal in the daemon's own envelope, read as one of its answers.
fn refusal(status: i64, error: Value) -> ToolError {
    workflow_error(&DaemonResponse { status, body: json!({ "error": error }) })
}

/// An enabled definition with errors is refused by the save (the daemon's rule): say so before any card.
fn assert_savable(workflow: &Workflow, problems: &[WorkflowProblem]) -> Result<()> {
    let errors = problems.iter().filter(|problem| problem.severity == WorkflowProblemSeverity::Error).count();
    if !workflow.enabled || errors == 0 {
        return Ok(());
    }
    let message = format!("An enabled workflow cannot have errors ({errors}). Fix them, or save it disabled");
    Err(refusal(400, json!({ "code": "INVALID_WORKFLOW", "message": message, "problems": problems })).into())
}

/// The prompts a preview shows: those the given agent blocks reference.
async fn prompts_for(api: &dyn DaemonApi, workflow: &Workflow, only: Option<&IndexSet<String>>) -> Result<ReferencedPrompts> {
    let nodes = workflow.nodes.iter().filter(|node| only.is_none_or(|only| only.contains(&node.id)));
    resolve_saved_prompts(api, &saved_prompt_ids_of(nodes)).await
}

fn union_label(union: &WorkflowUnion) -> String {
    let project = |path: &String| {
        let parts: Vec<&str> = path.split('/').collect();
        parts[parts.len().saturating_sub(2)..].join("/")
    };
    let mut names: Vec<String> = union.projects.iter().map(project).collect();
    names.extend(union.pending_workspaces.iter().map(|workspace| format!("a temporary project in {workspace}")));
    match names.len() {
        0 => "No project".to_owned(),
        1 => format!("Project {}", names[0]),
        _ => format!("Projects {}", names.join(", ")),
    }
}

/// The daemon's own "Operation N: " / "Item N: " prefix, dropped where the tool names the entry itself.
fn without_entry_prefix(message: &str) -> String {
    rt::re!(r"^(?:Operation|Item) \d+: ").replace(message, "")
}

/// The detail of an error as a record, and the index of the entry it names.
fn op_index(error: &ToolError) -> (Map<String, Value>, Option<usize>) {
    let detail = json::record(error.detail.as_ref()).cloned().unwrap_or_default();
    let index = detail.get("opIndex").and_then(json::int).and_then(|index| usize::try_from(index).ok());
    (detail, index)
}

/// A create refusal naming a failing entry: the daemon's opIndex counts the nodes, then the edges.
fn indexed_create_error(error: ToolError, node_count: usize) -> ToolError {
    let (mut detail, index) = op_index(&error);
    let Some(index) = index else { return error };
    let entry = if index < node_count { format!("nodes[{index}]") } else { format!("edges[{}]", index - node_count) };
    set(&mut detail, "entry", &entry);
    ToolError::with_detail(error.code, format!("{entry}: {}", without_entry_prefix(&error.message)), detail)
}

/// The op a refused patch fails on, found by replaying the ops locally on the revision the caller named (the same
/// `apply_workflow_patch` the daemon runs). A replay that applies cleanly names nothing, nor does one that cannot be made.
async fn replayed_op_index(api: &dyn DaemonApi, workflow_id: &str, revision: i64, ops: &[Value]) -> Option<usize> {
    let res = get(api, &workflow_routes::workflow(workflow_id)).await.ok()?;
    if res.status >= 400 {
        return None;
    }
    let current: Workflow = json::from_ref(res.body.get("workflow")?).ok()?;
    if current.revision != revision {
        return None;
    }
    let error = apply_workflow_patch(&current, &json::to_value(ops), &replay_env("replay", Date::now())).err()?;
    Some(error.downcast_ref::<WorkflowPatchError>()?.op_index)
}

/// Name the op a refused patch failed on. The daemon's body may carry it (`opIndex`); else, when the refusal is about one op (no
/// whole-workflow problems), a local replay finds it.
async fn indexed_patch_error(api: &dyn DaemonApi, workflow_id: &str, revision: i64, ops: &[Value], error: ToolError) -> Result<ToolError> {
    const NOT_ONE_OP: [&str; 5] = ["REVISION_CONFLICT", "WORKFLOW_NOT_FOUND", "WORKFLOWS_UNAVAILABLE", "INTERNAL", "HOST_UNAVAILABLE"];
    let (mut detail, mut index) = op_index(&error);
    let one_op = detail.get("problems").and_then(Value::as_array).is_none_or(Vec::is_empty);
    if index.is_none() && one_op && !NOT_ONE_OP.contains(&error.code.as_str()) {
        index = replayed_op_index(api, workflow_id, revision, ops).await;
    }
    let Some((index, op)) = index.and_then(|index| Some((index, text(ops.get(index)?, "op")))) else { return Ok(error) };
    let base = without_entry_prefix(&error.message);
    let already = Regex::new(&format!(r"\bops?\s*\[?#?{index}\b"), "i")?.test(&base);
    let message = if already { base } else { format!("ops[{index}] ({op}) failed: {base}") };
    set(&mut detail, "opIndex", index);
    set(&mut detail, "op", op);
    Ok(ToolError::with_detail(error.code, format!("{message} Nothing was saved."), detail))
}

// Tools

/// One block type, as listed: the daemon's info with the fields an author reads.
fn block_type_view(info: &Value) -> Map<String, Value> {
    pick(info, &["type", "category", "title", "description", "handles", "output", "example", "configSchema"])
}

/// Every tool here serves both kinds of caller.
fn both_audiences() -> Vec<Audience> {
    vec![Audience::External, Audience::Chat]
}

#[derive(Deserialize)]
struct BlockTypesArgs {
    r#type: Option<String>,
}

async fn run_list_block_types(args: BlockTypesArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let body = read(&*ctx.api, workflow_routes::BLOCK_TYPES, DaemonRequestOptions::default()).await?;
    let types = list(&body, "types");
    if let Some(wanted) = &args.r#type {
        let Some(one) = types.iter().find(|info| text(info, "type") == wanted) else {
            let names: Vec<&str> = types.iter().map(|info| text(info, "type")).collect();
            let wanted = clip_text(wanted, MAX_ECHO_CHARS);
            return Err(tool_error("NOT_FOUND", format!("The daemon lists no block type \"{wanted}\" (types: {}).", names.join(", "))));
        };
        // Its contract (arguments, result, limits…) too: the full listing carries every contract in the authoring guide already. An
        // older daemon sends none.
        let mut view = block_type_view(one);
        if !list(one, "guide").is_empty() {
            copy(&mut view, one, &["guide"]);
        }
        let mut result = object(json!({ "types": [view] }));
        copy(&mut result, &body, &["expressionGuide"]);
        return Ok(result);
    }
    let mut views: Vec<Map<String, Value>> = types.iter().map(block_type_view).collect();
    let mut omitted: Vec<&str> = vec![];
    let framed = |views: &[Map<String, Value>], omitted: &[&str]| {
        let mut result = Map::new();
        set(&mut result, "types", views);
        copy(&mut result, &body, &["expressionGuide"]);
        set(&mut result, "authoringGuide", WORKFLOW_AUTHORING_GUIDE.as_str());
        if !omitted.is_empty() {
            set(&mut result, "configSchemasOmitted", omitted);
            set(&mut result, "schemaNote", "Schemas omitted to fit: list_workflow_block_types {type} returns one in full.");
        }
        result
    };
    // Over budget: drop config schemas, largest first; the examples and the guides stay.
    let mut by_size: Vec<(usize, i64)> = types.iter().map(|info| result_bytes(info.get("configSchema").unwrap_or(&Value::Null))).enumerate().collect();
    by_size.sort_by_key(|&(_, size)| std::cmp::Reverse(size));
    let mut result = framed(&views, &omitted);
    for (i, _) in by_size {
        if result_bytes(&result) <= WORKFLOW_RESULT_BUDGET {
            break;
        }
        json::delete(&mut views[i], "configSchema");
        omitted.push(text(&types[i], "type"));
        result = framed(&views, &omitted);
    }
    Ok(result)
}

fn list_block_types() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_workflow_block_types".into(),
        title: "List workflow block types".into(),
        description: "Read this before authoring a workflow: every block type (config schema, example, output shape and handles), the {{ }} expression guide and an authoring guide with a worked example. `type` returns one block's full contract: its whole config schema (even one the list omitted: configSchemasOmitted) and its guide sections.".into(),
        input: z::shape([("type", z::string().min(1).optional().describe("Only this block type."))]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(OrquesterTool::new(spec, async |_: BlockTypesArgs, _: ScopeContext| Ok(ScopeClaim::default()), run_list_block_types))
}

#[derive(Deserialize)]
struct ListWorkflowsArgs {
    project: Option<String>,
}

/// The path of the named project, else (chat) of the caller's own; `None`: neither.
async fn project_path(ctx: &ScopeContext, project: Option<&str>) -> Result<Option<String>> {
    if let Some(project) = project {
        return Ok(Some(resolve_project(&*ctx.api, project, ctx.caller.thread()).await?.path));
    }
    match own_project_arg(ctx) {
        Some(own) => Ok(Some(resolve_project(&*ctx.api, &own, None).await?.path)),
        None => Ok(None),
    }
}

/// list_workflows' project: the argument, else (chat) the caller's own; `None` = every workflow (external only).
async fn list_project(ctx: &ScopeContext, project: Option<&str>) -> Result<Option<String>> {
    let path = project_path(ctx, project).await?;
    if path.is_none() && !ctx.caller.is_external() {
        return Err(invalid("This chat has no project of its own: pass project (\"<workspace>/<project>\", list_projects)."));
    }
    Ok(path)
}

fn reads_project(path: Option<String>) -> ScopeClaim {
    ScopeClaim { projects: path.into_iter().collect(), reads: ScopeReads::Metadata, ..Default::default() }
}

async fn list_workflows_scope(args: ListWorkflowsArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    Ok(reads_project(list_project(&ctx, args.project.as_deref()).await?))
}

async fn run_list_workflows(args: ListWorkflowsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let path = list_project(&ctx, args.project.as_deref()).await?;
    let options = path.map(|path| with_query([("projectPath", &path)])).unwrap_or_default();
    let body = read(api, workflow_routes::LIST, options).await?;
    let dir = api.workspaces_dir();
    let rows = list(&body, "workflows").iter().map(|workflow| workflow_summary_view(workflow, &dir)).collect();
    let mut result = Map::new();
    if fit_rows(&mut result, "workflows", rows, None) {
        set(&mut result, "note", "Workflows past the result size cap were left out: pass project to list fewer.");
    }
    Ok(result)
}

fn list_workflows() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_workflows".into(),
        title: "List automated workflows".into(),
        description: "A project's automated workflows: id, name, enabled, revision, triggers, last run, active runs and error count.".into(),
        input: z::shape([("project", z::string().optional().describe("An absolute path or \"<workspace>/<project>\"."))]),
        audiences: both_audiences(),
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, list_workflows_scope, run_list_workflows)
            .with_chat_note("Default: this chat's project.")
            .with_external_note("Without project: every workflow."),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetWorkflowArgs {
    workflow_id: String,
    node: Option<String>,
}

async fn run_get_workflow(args: GetWorkflowArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let read = read_workflow(api, &args.workflow_id).await?;
    let (workflow, problems) = (&read.workflow, &read.problems);
    let mut head = object(json!({
        "workflowId": workflow.id,
        "name": workflow.name,
        "revision": workflow.revision,
        "enabled": workflow.enabled,
        "project": workflow_project_label(&workflow.project, &api.workspaces_dir()),
    }));
    if let Some(declared) = workflow_run_inputs(&workflow.nodes, None) {
        set(&mut head, "inputs", inputs_view(declared));
        set(&mut head, "inputsNote", INPUTS_NOTE);
    }
    let Some(node) = &args.node else {
        spread(&mut head, object_of(&problems_view(problems)));
        return Ok(definition_view(workflow, head));
    };
    let node = find_node(workflow, node)?;
    let own: Vec<WorkflowProblem> = problems.iter().filter(|problem| problem.node_id.as_ref() == Some(&node.id)).cloned().collect();
    let names: IndexMap<&str, &str> = workflow.nodes.iter().map(|n| (n.id.as_str(), n.name.as_str())).collect();
    let touching = workflow.edges.iter().filter(|edge| edge.source == node.id || edge.target == node.id);
    let edges: Vec<Value> = touching.map(|edge| json!({ "edgeId": edge.id, "text": connection_text(&names, edge) })).collect();
    let framed = |node: &Value| {
        let mut view = head.clone();
        set(&mut view, "node", node);
        set(&mut view, "connections", &edges);
        spread(&mut view, object_of(&problems_view(&own)));
        view
    };
    let (value, cut) = fit_long_strings(json::to_value(node), "node", WORKFLOW_RESULT_BUDGET, |v| {
        let mut view = framed(v);
        set(&mut view, "truncatedFields", Vec::<String>::new());
        set(&mut view, "truncationNote", TRUNCATION_NOTE);
        view
    });
    let mut result = framed(&value);
    if !cut.is_empty() {
        set(&mut result, "truncatedFields", &cut[..cut.len().min(50)]);
        set(&mut result, "truncationNote", TRUNCATION_NOTE);
    }
    Ok(result)
}

fn get_workflow() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_workflow".into(),
        title: "Get a workflow".into(),
        description: "A workflow's definition (blocks, edges, settings), its revision (update_workflow and run_workflow need it) and validation problems. `connections` lists edges by block name. Long texts are cut to fit (truncatedFields); `node` reads one block with more room.".into(),
        input: z::shape([("workflowId", workflow_id_arg()), ("node", z::string().min(1).optional().describe("Only this block (id or name)."))]),
        audiences: both_audiences(),
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: GetWorkflowArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() { Ok(ScopeClaim::default()) } else { workflow_home(&ctx, &args.workflow_id).await }
    };
    define_tool(OrquesterTool::new(spec, scope, run_get_workflow))
}

/// What a write answers: the definition (fitted), its revision and problems, and what to do next. `verb`: "created" or "updated".
fn write_result(api: &dyn DaemonApi, body: &Value, verb: &str) -> Result<Map<String, Value>> {
    let problems = problems_view(&sanitize_problems(body.get("problems")));
    let workflow: Workflow = json::from_ref(body.get("workflow").unwrap_or(&Value::Null))?;
    let mut next = vec![];
    if problems.error_count > 0 {
        next.push("Fix the problems of severity \"error\" with update_workflow (the workflow cannot be enabled until then).");
    }
    if !workflow.enabled {
        next.push("It is disabled: its schedule/git triggers do not fire until update_workflow ops [{\"op\":\"set_enabled\",\"enabled\":true}]; run_workflow {workflowId, revision} runs it now.");
    }
    let mut extra = Map::new();
    set(&mut extra, verb, true);
    set(&mut extra, "workflowId", &workflow.id);
    set(&mut extra, "name", &workflow.name);
    set(&mut extra, "revision", workflow.revision);
    set(&mut extra, "enabled", workflow.enabled);
    set(&mut extra, "project", workflow_project_label(&workflow.project, &api.workspaces_dir()));
    spread(&mut extra, object_of(&problems));
    if !next.is_empty() {
        set(&mut extra, "next", next.join(" "));
    }
    Ok(definition_view(&workflow, extra))
}

/// A dry run's answer: the problems the save would see, and the projects it would run in.
fn dry_run_result(problems: &[WorkflowProblem], union: &WorkflowUnion, extra: Map<String, Value>) -> Map<String, Value> {
    let view = problems_view(problems);
    let mut result = object(json!({ "dryRun": true, "saved": false, "valid": view.error_count == 0 }));
    spread(&mut result, extra);
    spread(&mut result, object_of(&view));
    set(&mut result, "projects", union_label(union));
    result
}

fn tier_of_write(dry_run: bool) -> Tier {
    if dry_run { Tier::Read } else { Tier::Admin }
}

async fn create_scope(args: CreateArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    let plan = plan_create(&args, &ctx).await?;
    let definition = match &plan.draft {
        Ok(draft) => draft.into(),
        Err(_) => raw_definition(plan.request.get("project"), list(&plan.request, "nodes").iter()),
    };
    let union = workflow_union(&*ctx.api, [definition]).await?;
    Ok(ScopeClaim { reads: ScopeReads::Metadata, writes: !args.dry_run, ..union_scope(&union) })
}

async fn create_card(args: CreateArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let draft = plan_create(&args, &ctx).await?.draft?;
    let problems = validate_definition(api, &draft).await?;
    assert_savable(&draft, &problems)?;
    let union = workflow_union(api, [&draft]).await?;
    let prompts = prompts_for(api, &draft, None).await?;
    let dir = api.workspaces_dir();
    // (A create always cards: no grant covers a workflow before it exists; its later edits of a secret-reading block are never granted,
    // `changes_secret_use` on update.)
    let mut sections = vec![];
    if draft.enabled {
        sections.push(caution("Created ENABLED: its schedule and git triggers start firing at once."));
    }
    sections.push(workflow_fields(&draft, &dir, None));
    let children_join_grant = union_grantable(api, &union, &ctx.caller).await;
    sections.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions { children_join_grant }).await);
    sections.extend(definition_sections(&draft, &prompts, &dir, None));
    sections.extend(problem_sections(&problems));
    let enabling = if draft.enabled { " and enable it" } else { "" };
    let mut preview = ApprovalPreview {
        title: format!("{} wants to create the workflow \"{}\"{enabling}", agent_label(&ctx.caller), draft.name),
        scope_label: union_label(&union),
        sections,
        pins: Some(preview_pins(None, &prompts, Some(&union))),
        ..Default::default()
    };
    union_grant_fields(&union).apply_to(&mut preview);
    Ok(preview)
}

async fn run_create(args: CreateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let plan = plan_create(&args, &ctx).await?;
    if args.dry_run {
        let draft = plan.draft?;
        let union = workflow_union(api, [&draft]).await?;
        return Ok(dry_run_result(&validate_definition(api, &draft).await?, &union, Map::new()));
    }
    // What the user approved is what is saved: the prompts the card showed are unchanged (§7.2).
    if let Some(approval) = &ctx.approval {
        let options = VerifyPinsOptions { creating: true, via: Some(approval.outcome), ..Default::default() };
        verify_pins(api, approval.pins.as_ref(), options).await?;
    }
    let res = api.request(DaemonMethod::Post, workflow_routes::CREATE, with_body(plan.request)).await?;
    if res.status >= 400 {
        return Err(indexed_create_error(workflow_error(&res), args.nodes.len()).into());
    }
    write_result(api, &res.body, "created")
}

fn create_workflow() -> AnyOrquesterTool {
    let edge = z::object([
        ("source", node_ref()),
        ("sourceHandle", z::string().min(1).optional()),
        ("target", node_ref()),
        ("loop", loop_arg().optional()),
    ]);
    let spec = ToolSpec {
        name: "create_workflow".into(),
        title: "Create a workflow".into(),
        description: "Create an automated workflow from blocks and edges (read list_workflow_block_types first). Edges and {{ nodes.<Name>.output… }} use block names. Created disabled unless enabled:true. dryRun:true only validates. Returns the definition, its revision and validation problems.".into(),
        input: z::shape([
            ("name", z::string().min(1).max(WORKFLOW_LIMITS.max_name_length)),
            ("description", z::string().optional().describe("What it does, in a sentence.")),
            ("project", project_arg_schema().describe("Where it runs: an existing project (\"<workspace>/<project>\"), or temp: a fresh project per run.")),
            ("settings", settings_schema().optional().describe("Defaults: overlap skip, maxConcurrent 2, timezone the host's (IANA).")),
            ("nodes", z::array(node_input_schema()).max(WORKFLOW_LIMITS.max_nodes)),
            (
                "edges",
                z::array(edge.strict())
                    .max(WORKFLOW_LIMITS.max_edges)
                    .default(json!([]))
                    .describe("By block name or id; sourceHandle defaults to success; loop makes a loop edge back to an earlier block."),
            ),
            ("enabled", z::boolean().default(false).describe("Enable its triggers at once (refused while it has errors).")),
            ("dryRun", dry_run_arg()),
            ("reason", reason_arg()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: PerCall::by(|args: &CreateArgs, _| tier_of_write(args.dry_run)),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, create_scope, run_create)
            .with_chat_note(ADMIN_DRY_RUN_NOTE)
            .with_chat_only_input(&["reason"])
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(create_card),
    )
}

async fn update_scope(args: UpdateArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    let plan = plan_update(&args, &ctx).await?;
    // The union of before and after: an edit touches where the workflow ran and where it will run.
    let mut definitions: Vec<UnionDefinition> = vec![(&plan.current).into()];
    match &plan.after {
        Ok(after) => definitions.push(after.into()),
        Err(_) => {
            let fields = |op: &str, field: &str| -> Vec<&Value> {
                plan.ops.iter().filter(|entry| text(entry, "op") == op).filter_map(|entry| entry.get(field)).collect()
            };
            definitions.push(raw_definition(None, fields("add_node", "node").into_iter()));
            definitions.extend(fields("set_project", "project").into_iter().map(|project| raw_definition(Some(project), [].iter())));
        }
    }
    let union = workflow_union(&*ctx.api, definitions).await?;
    Ok(ScopeClaim { reads: ScopeReads::Metadata, writes: !args.dry_run, ..union_scope(&union) })
}

async fn update_card(args: UpdateArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let plan = plan_update(&args, &ctx).await?;
    let (current, after) = (plan.current, plan.after?);
    let problems = validate_definition(api, &after).await?;
    assert_savable(&after, &problems)?;
    let union = workflow_union(api, [&current, &after]).await?;
    let dir = api.workspaces_dir();
    let diff = graph_diff(&current, &after, &dir);
    // Enabling arms every block, and moving the workflow runs every block somewhere new: then the whole definition is shown; otherwise
    // the blocks the edit adds or changes, in full.
    let enables = after.enabled && !current.enabled;
    let everything = enables || json::stringify(&current.project) != json::stringify(&after.project);
    let only = (!everything).then_some(&diff.touched);
    let prompts = prompts_for(api, &after, only).await?;
    // Adding or changing a block that reads a secret, or retargeting one: never granted.
    let secret_use = changes_secret_use(&after, &diff.touched);
    // Workflows that run this one: the edit changes what they run (covered only with them).
    let caller_list = workflow_callers(api, &current.id).await?;
    let callers = caller_parts(caller_list.as_deref(), CallerVerb::Change);
    let mut sections = vec![];
    if enables {
        sections.push(caution("Enables the workflow: its schedule and git triggers start firing."));
    }
    if secret_use {
        sections.push(SECRET_USE_NOTE.clone());
    }
    sections.extend(diff.sections);
    sections.extend(callers.sections);
    sections.push(json_code("Ops", json::stringify_pretty(&args.ops, 2)));
    sections.push(workflow_fields(&after, &dir, Some("The workflow after the change")));
    let children_join_grant = !secret_use && union_grantable(api, &union, &ctx.caller).await;
    sections.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions { children_join_grant }).await);
    sections.extend(definition_sections(&after, &prompts, &dir, only));
    sections.extend(problem_sections(&problems));
    let verb = if enables {
        "enable"
    } else if !after.enabled && current.enabled {
        "disable"
    } else {
        "change"
    };
    // The callers too: the write is refused if they changed since (CALLERS_CHANGED → PREVIEW_STALE).
    let mut pins = preview_pins(Some((&current).into()), &prompts, Some(&union));
    pins.extend(callers_pin(&current.id, caller_list.as_deref()));
    let mut preview = ApprovalPreview {
        title: format!("{} wants to {verb} the workflow \"{}\"", agent_label(&ctx.caller), current.name),
        scope_label: union_label(&union),
        sections,
        pins: Some(pins),
        workflow_id: Some(current.id),
        ..Default::default()
    };
    // A grant covers the edit only if it covers every sub-workflow it wires in (§7.6), and every workflow that runs this one.
    union_grant_fields(&union).apply_to(&mut preview);
    callers.grant.apply_to(&mut preview);
    if secret_use {
        preview.ungrantable = Some(true);
    }
    Ok(preview)
}

/// A JSON text of a card.
fn json_code(title: &str, text: String) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.to_owned(), language: Some("json".to_owned()), text, partial: None, sha256: None }
}

async fn run_update(args: UpdateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    if args.dry_run {
        let plan = plan_update(&args, &ctx).await?;
        let after = plan.after?;
        let union = workflow_union(api, [&plan.current, &after]).await?;
        let mut extra = object(json!({ "revision": plan.current.revision }));
        if let Some(ApprovalPreviewSection::Changes { items, .. }) = graph_diff(&plan.current, &after, &api.workspaces_dir()).sections.first() {
            set(&mut extra, "changes", items);
        }
        return Ok(dry_run_result(&validate_definition(api, &after).await?, &union, extra));
    }
    let ops = convert_ops(api, &args.ops, &ctx.caller).await?;
    let approval = ctx.approval.as_ref();
    let pins = approval.and_then(|approval| approval.pins.as_ref());
    let via = approval.map(|approval| approval.outcome);
    if pins.is_some() {
        let current = read_workflow(api, &args.workflow_id).await?.workflow;
        verify_pins(api, pins, VerifyPinsOptions { current: Some((&current).into()), via, ..Default::default() }).await?;
    }
    let mut body = json!({ "revision": args.revision, "ops": ops });
    if let Some(callers) = expected_callers(pins, &args.workflow_id) {
        body["expectCallers"] = callers.into();
    }
    let res = api.request(DaemonMethod::Post, &workflow_routes::patch(&args.workflow_id), with_body(body)).await?;
    if res.status >= 400 {
        let error = workflow_error(&res);
        // Edited between the card and this write: the user approved another revision (§7.2).
        if via.is_some() && error.code == "REVISION_CONFLICT" {
            return Err(stale_preview(&format!("The workflow changed {}; nothing was saved.", passed_phrase(via))));
        }
        if via.is_some() && error.code == "CALLERS_CHANGED" {
            return Err(callers_stale(via));
        }
        return Err(indexed_patch_error(api, &args.workflow_id, args.revision, &ops, error).await?.into());
    }
    write_result(api, &res.body, "updated")
}

fn update_workflow() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "update_workflow".into(),
        title: "Edit a workflow".into(),
        description: "Edit a workflow with patch ops, applied in order and atomically (prefer this to recreating it). `revision` must be the current one (else REVISION_CONFLICT: re-read with get_workflow). Blocks are named by id or name. update_node's `set` takes name, config, disabled, notes, retry, timeoutMinutes, projectOverride, position; config merges one level deep; null clears a key. rename_node rewrites references to the block. disconnect takes edgeId, or source and target. set_pinned with output null unpins. dryRun:true only validates. A failing op is named by index and nothing is saved.".into(),
        input: z::shape([
            ("workflowId", workflow_id_arg()),
            ("revision", z::number().int().nonnegative().describe("From get_workflow or the last write.")),
            ("ops", z::array(op_schema()).min(1).max(500)),
            ("dryRun", dry_run_arg()),
            ("reason", reason_arg()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: PerCall::by(|args: &UpdateArgs, _| tier_of_write(args.dry_run)),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, update_scope, run_update)
            .with_chat_note(ADMIN_DRY_RUN_NOTE)
            .with_chat_only_input(&["reason"])
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(update_card),
    )
}

fn stale_preview(message: &str) -> rt::Error {
    tool_error("PREVIEW_STALE", format!("{message} Re-read it (get_workflow) and call again."))
}

/// The workflows that run this one changed between the card (or the grant's check) and the write.
fn callers_stale(via: Option<PassedBy>) -> rt::Error {
    stale_preview(&format!("The workflows that run this one as a sub-workflow changed {}; nothing was done.", passed_phrase(via)))
}

struct RunCount {
    total: usize,
    active: usize,
}

/// Every run of a workflow, paged to the end (the store keeps at most `runs_per_workflow`).
async fn count_runs(api: &dyn DaemonApi, workflow_id: &str) -> Result<RunCount> {
    let mut count = RunCount { total: 0, active: 0 };
    let mut before: Option<String> = None;
    for _ in 0..10 {
        let options = match &before {
            Some(before) => with_query([("limit", "50"), ("before", before)]),
            None => with_query([("limit", "50")]),
        };
        let res = api.request(DaemonMethod::Get, &workflow_routes::runs(workflow_id), options).await?;
        if res.status >= 400 {
            break;
        }
        let runs = list(&res.body, "runs");
        count.total += runs.len();
        count.active += runs.iter().filter(|run| run_active(run)).count();
        before = truthy_text(&res.body, "before").map(str::to_owned);
        if before.is_none() {
            break;
        }
    }
    Ok(count)
}

/// The claim of a change to a stored workflow: its whole union.
async fn stored_union_scope(ctx: &ScopeContext, workflow_id: &str) -> Result<ScopeClaim> {
    let workflow = read_workflow(&*ctx.api, workflow_id).await?.workflow;
    let union = workflow_union(&*ctx.api, [&workflow]).await?;
    Ok(ScopeClaim { writes: true, ..union_scope(&union) })
}

/// [`stored_union_scope`] of a chat's call that also reads the definition or runs it.
async fn stored_scope(ctx: &ScopeContext, workflow_id: &str) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    Ok(ScopeClaim { reads: ScopeReads::Metadata, ..stored_union_scope(ctx, workflow_id).await? })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowArgs {
    workflow_id: String,
}

async fn delete_card(args: WorkflowArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let workflow = read_workflow(api, &args.workflow_id).await?.workflow;
    let union = workflow_union(api, [&workflow]).await?;
    let runs = count_runs(api, &workflow.id).await?;
    let secrets = api.request(DaemonMethod::Get, workflow_routes::SECRETS, with_query([("workflowId", &workflow.id)])).await?;
    let listed = if secrets.status < 400 { list(&secrets.body, "secrets") } else { &[] };
    let own: Vec<&str> = listed.iter().filter(|secret| text(secret, "scope") == "workflow").map(|secret| text(secret, "name")).collect();
    let caller_list = workflow_callers(api, &workflow.id).await?;
    let callers = caller_parts(caller_list.as_deref(), CallerVerb::Delete);
    let cancels = if runs.active > 0 { format!(", cancels its {} active run(s)", runs.active) } else { String::new() };
    let mut sections = vec![
        ApprovalPreviewSection::Warning {
            level: ApprovalPreviewWarningLevel::Danger,
            text: format!(
                "Deletes the workflow for good{cancels} and removes its {} recorded run(s) and {} own secret(s). This cannot be undone.",
                runs.total,
                own.len()
            ),
        },
        workflow_fields(&workflow, &api.workspaces_dir(), None),
        fields(
            "Removed with it",
            vec![
                row("Runs", runs.total.to_string()),
                row("Its own secrets", if own.is_empty() { "none".to_owned() } else { own.join(", ") }),
            ],
        ),
    ];
    sections.extend(callers.sections);
    sections.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions::default()).await);
    let mut pins = preview_pins(Some((&workflow).into()), &ReferencedPrompts::new(), None);
    pins.extend(callers_pin(&workflow.id, caller_list.as_deref()));
    let mut preview = ApprovalPreview {
        title: format!("{} wants to delete the workflow \"{}\"", agent_label(&ctx.caller), workflow.name),
        scope_label: union_label(&union),
        sections,
        pins: Some(pins),
        workflow_id: Some(workflow.id),
        ..Default::default()
    };
    callers.grant.apply_to(&mut preview);
    if !union.missing.is_empty() {
        preview.ungrantable = Some(true);
    }
    Ok(preview)
}

async fn run_delete(args: WorkflowArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let approval = ctx.approval.as_ref();
    let pins = approval.and_then(|approval| approval.pins.as_ref());
    let via = approval.map(|approval| approval.outcome);
    verify_pins(api, pins, VerifyPinsOptions { via, ..Default::default() }).await?;
    let options = expected_callers(pins, &args.workflow_id).map(|callers| with_query([("expectCallers", &callers.join(","))])).unwrap_or_default();
    let res = api.request(DaemonMethod::Delete, &workflow_routes::workflow(&args.workflow_id), options).await?;
    if res.status >= 400 {
        let error = workflow_error(&res);
        return Err(if via.is_some() && error.code == "CALLERS_CHANGED" { callers_stale(via) } else { error.into() });
    }
    Ok(object(json!({ "deleted": true, "workflowId": args.workflow_id })))
}

fn delete_workflow() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "delete_workflow".into(),
        title: "Delete a workflow".into(),
        description: "Delete a workflow for good, with its run history and own secrets; its active runs are cancelled. To pause it instead: update_workflow op set_enabled false.".into(),
        input: z::shape([
            ("workflowId", workflow_id_arg()),
            ("confirm", z::literal(true).describe("Must be true: this cannot be undone.")),
            ("reason", reason_arg()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Admin.into(),
        annotations: DESTRUCTIVE,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, async |args: WorkflowArgs, ctx: ScopeContext| stored_scope(&ctx, &args.workflow_id).await, run_delete)
            .with_chat_note(ADMIN_NOTE)
            .with_chat_only_input(&["reason"])
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(delete_card),
    )
}

/// An outline shape cut to its type (and a list's length): what is left when the keys do not fit.
fn bare_shape(shape: &Value) -> Map<String, Value> {
    pick(shape, &["type", "length", "note?"])
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewExpressionArgs {
    workflow_id: String,
    template: Option<String>,
    templates: Option<Vec<String>>,
    node: Option<String>,
    run_id: Option<String>,
    use_pinned: bool,
    mode: String,
}

async fn run_preview_expression(args: PreviewExpressionArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let templates = match (args.template, args.templates) {
        (Some(template), None) => vec![template],
        (None, Some(templates)) => templates,
        _ => return Err(invalid("Pass template (one text) or templates (a list), not both and not neither.")),
    };
    let mut body = json!({ "templates": templates, "mode": args.mode, "usePinned": args.use_pinned });
    if let Some(node) = args.node {
        body["node"] = node.into();
    }
    if let Some(run_id) = args.run_id {
        body["runId"] = run_id.into();
    }
    let res = ctx.api.request(DaemonMethod::Post, &workflow_routes::expression_preview(&args.workflow_id), with_body(body)).await?;
    let preview: Value = expect_workflow_ok(res)?;
    let result_view = |(i, result): (usize, &Value)| {
        let mut view = object(json!({ "template": clip_text(templates.get(i).map_or("", String::as_str), 300) }));
        spread(&mut view, object(result.clone()));
        Value::Object(view)
    };
    let results: Value = list(&preview, "results").iter().enumerate().map(result_view).collect();
    let mut head = Map::new();
    set(&mut head, "workflowId", &args.workflow_id);
    set(&mut head, "node", json::get(&preview, &["node", "name"]));
    copy(&mut head, &preview, &["source"]);
    let mut available = json::get_object(&preview, &["available"]).cloned().unwrap_or_default();
    let framed = |results: &Value, available: &Map<String, Value>| {
        let mut view = head.clone();
        set(&mut view, "results", results);
        set(&mut view, "available", available);
        copy(&mut view, &preview, &["notes"]);
        view
    };
    let budget = WORKFLOW_RESULT_BUDGET;
    // Too big: the outline goes down to types first (the results are what was asked for).
    if result_bytes(&framed(&results, &available)) > budget {
        for key in ["input", "trigger"] {
            if let Some(shape) = available.get(key).filter(|shape| json::truthy(shape)).map(bare_shape) {
                set(&mut available, key, shape);
            }
        }
        let node_view = |node: &Value| {
            let mut view = pick(node, &["status"]);
            if let Some(output) = truthy(node, "output") {
                set(&mut view, "output", bare_shape(output));
            }
            copy_clipped(&mut view, node, "error", 120);
            view
        };
        let nodes = json::record(available.get("nodes")).into_iter().flatten();
        let nodes: Map<String, Value> = nodes.map(|(name, node)| (name.clone(), node_view(node).into())).collect();
        set(&mut available, "nodes", nodes);
        set(&mut available, "keysOmitted", true);
    }
    let flagged = |results: &Value| {
        let mut view = framed(results, &available);
        set(&mut view, "truncatedFields", Vec::<String>::new());
        set(&mut view, "truncationNote", PREVIEW_TRUNCATION_NOTE);
        view
    };
    let (mut shown, cut) = fit_long_strings(results, "results", budget, flagged);
    // Still too big (a value of many small parts): values become the head of their JSON text.
    if result_bytes(&flagged(&shown)) > budget {
        let mut results: Vec<Map<String, Value>> = shown.as_array_mut().map(std::mem::take).unwrap_or_default().into_iter().map(object).collect();
        let values: Vec<Option<Value>> = results.iter_mut().map(|result| json::delete(result, "value")).collect();
        let room = (budget - result_bytes(&flagged(&json::to_value(&results)))).max(0);
        let share = (room / results.len().max(1) as i64 - 64).max(0);
        for (result, value) in results.iter_mut().zip(values) {
            if let Some(value) = value {
                set(result, "valueJson", fit_json_bytes(&json::stringify(&value), share).text);
                set(result, "truncated", true);
            }
        }
        shown = json::to_value(&results);
    }
    let mut out = framed(&shown, &available);
    if !cut.is_empty() {
        set(&mut out, "truncatedFields", cut_paths(&cut));
        set(&mut out, "truncationNote", PREVIEW_TRUNCATION_NOTE);
    }
    Ok(out)
}

fn preview_expression() -> AnyOrquesterTool {
    let limits = EXPRESSION_PREVIEW_LIMITS;
    let spec = ToolSpec {
        name: "preview_expression".into(),
        title: "Preview a {{ }} template".into(),
        description: "Render {{ }} templates against a workflow's recorded data (a past run and/or pinned outputs) without running anything. Returns each result, the warnings a run would record, parse errors, and `available`: what the context holds (input, trigger, readable blocks' output keys, secret names) for finding paths. Secrets render as «secret:NAME».".into(),
        input: z::shape([
            ("workflowId", workflow_id_arg()),
            (
                "template",
                z::string().max(limits.max_template_length).optional().describe("One template, e.g. \"{{ nodes.Claude.output.text }}\"; or pass templates."),
            ),
            ("templates", z::array(z::string().max(limits.max_template_length)).min(1).max(limits.max_templates).optional()),
            (
                "node",
                z::string()
                    .min(1)
                    .optional()
                    .describe("The block (id or name) holding the template: it sets `input` and hides itself and its downstream. Omitted: `input` is empty."),
            ),
            ("runId", z::string().min(1).optional().describe("Default: the latest run that reached `node`, else the latest run.")),
            (
                "usePinned",
                z::boolean().default(false).describe("Pinned outputs (set_pinned) replace recorded ones, as in a test run; works with no run."),
            ),
            (
                "mode",
                z::enum_(["text", "value"])
                    .default("text")
                    .describe("text: as a text field renders. value: a lone {{ }} keeps its raw value (rule sides, Stop values, sub-workflow input)."),
            ),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: PreviewExpressionArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() { Ok(ScopeClaim::default()) } else { workflow_home(&ctx, &args.workflow_id).await }
    };
    define_tool(OrquesterTool::new(spec, scope, run_preview_expression))
}

/// A run's home: the project it runs in (a temp run's own directory once created), else its frozen definition's project, so a deleted
/// workflow's run still has one.
async fn run_home(ctx: &ScopeContext, run_id: &str, writes: bool) -> Result<ScopeClaim> {
    let api = &*ctx.api;
    let run = read_run(api, run_id).await?;
    let mut home = ScopeClaim::default();
    if let Some(path) = truthy_text(&run, "projectPath") {
        home = home_scope(api, Some(&WorkflowProject::Existing { project_path: path.to_owned(), extra: Map::new() })).await;
    }
    if home.projects.is_empty() {
        let project = json::get(&run, &["definition", "project"]).and_then(|project| json::from_ref::<WorkflowProject>(project).ok());
        home = home_scope(api, project.as_ref()).await;
    }
    Ok(ScopeClaim { reads: ScopeReads::Metadata, writes, ..home })
}

/// Cancels a started run: what happened, truthfully (a cancel that failed included), and the refusal's detail.
async fn cancel_started(api: &dyn DaemonApi, run_id: &str) -> (String, Map<String, Value>) {
    let cancel = api.request(DaemonMethod::Post, &workflow_routes::run_cancel(run_id), DaemonRequestOptions::default()).await;
    let status = cancel.ok().map(|res| res.status);
    let outcome = match status {
        Some(..400) => "it was cancelled".to_owned(),
        Some(400..500) => "it had already ended".to_owned(),
        _ => format!("it could NOT be cancelled (the cancel failed): cancel it with cancel_workflow_run {{runId: \"{run_id}\"}}"),
    };
    let cancelled = status.is_some_and(|status| status < 400);
    (outcome, object(json!({ "runId": run_id, "cancelled": cancelled })))
}

/// Cancels a started run that froze another revision, or whose definition could not be read back, and refuses the call.
async fn refuse_started_run(api: &dyn DaemonApi, run_id: &str, asked: i64, ran: Option<i64>, via: Option<PassedBy>) -> rt::Error {
    let (outcome, detail) = cancel_started(api, run_id).await;
    let Some(ran) = ran else {
        let message = format!("Run {run_id} started, but its definition could not be checked against revision {asked}, so {outcome}.");
        return ToolError::with_detail("RUN_UNVERIFIED", message, detail).into();
    };
    let passed = via.map(|via| format!(", {}", passed_phrase(Some(via)))).unwrap_or_default();
    let message = format!("The workflow changed (revision {asked} → {ran}) as run {run_id} started{passed}; {outcome}.");
    if via.is_none() {
        return ToolError::with_detail("REVISION_CONFLICT", message, detail).into();
    }
    ToolError::with_detail("PREVIEW_STALE", format!("{message} Re-read it (get_workflow) and call again."), detail).into()
}

/// A started run whose frozen sub-workflow is not the one pinned: cancelled, PREVIEW_STALE.
async fn refuse_stale_child_run(api: &dyn DaemonApi, run_id: &str, child: &str, via: Option<PassedBy>) -> rt::Error {
    let (outcome, detail) = cancel_started(api, run_id).await;
    let passed = passed_phrase(via);
    let message =
        format!("The sub-workflow {child} changed as run {run_id} started, {passed}; {outcome}. Re-read it (get_workflow) and call again.");
    ToolError::with_detail("PREVIEW_STALE", message, detail).into()
}

/// The revision a run must start from; a mismatch before any card is the caller's stale read.
fn revision_conflict(current: i64, asked: i64) -> ToolError {
    refusal(409, json!({ "code": "REVISION_CONFLICT", "message": format!("The workflow is at revision {current}, not {asked}") }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunWorkflowArgs {
    workflow_id: String,
    #[serde(with = "rt::serde_ext::int")]
    revision: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::present")]
    input: Option<Value>,
    wait: bool,
    #[serde(with = "rt::serde_ext::int")]
    timeout_seconds: i64,
    force: bool,
}

fn flagged_row(label: &str, value: &str) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { state: Some(ApprovalPreviewFieldState::Flagged), ..row(label, value) }
}

async fn run_card(args: RunWorkflowArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let read = read_workflow(api, &args.workflow_id).await?;
    let workflow = read.workflow;
    if workflow.revision != args.revision {
        return Err(revision_conflict(workflow.revision, args.revision).into());
    }
    // An input its declared inputs refuse never reaches the user: the daemon would refuse the run anyway.
    let checked = workflow_run_inputs(&workflow.nodes, None)
        .map(|declared| validate_workflow_input(Some(declared), args.input.as_ref(), ValidateWorkflowInputOptions::default()))
        .transpose()?;
    if let Some(checked) = checked.as_ref().filter(|checked| !checked.errors.is_empty()) {
        return Err(invalid_input_error(&checked.errors).into());
    }
    let union = workflow_union(api, [&workflow]).await?;
    let prompts = prompts_for(api, &workflow, None).await?;
    let dir = api.workspaces_dir();
    let mut run_rows = vec![
        row("Workflow", format!("{} ({})", workflow.name, workflow.id)),
        row("Revision", workflow.revision.to_string()),
        row("Enabled", if workflow.enabled { "yes" } else { "no (a manual run works anyway)" }),
        row("Project", workflow_project_label(&workflow.project, &dir)),
    ];
    if args.force {
        run_rows.push(flagged_row("Overlap", "force: runs even if a run is active"));
    }
    let run_fields = fields("Run", run_rows);
    // With declared inputs, the input as the run stores it (defaults applied).
    let title = if checked.is_some() { "Input ({{ trigger.input }}, defaults applied)" } else { "Input ({{ trigger.input }})" };
    let run_input = checked.map_or(args.input, |checked| checked.value);
    let input_section = json_code(title, run_input.map_or_else(|| "null".to_owned(), |input| json::stringify_pretty(&input, 2)));
    let problem_parts = problem_sections(&read.problems);
    // (Callers are not checked here: running a workflow another workflow calls does not change what that one runs; only an update or a
    // delete does.)
    let mut preview = ApprovalPreview {
        title: format!("{} wants to run the workflow \"{}\"", agent_label(&ctx.caller), workflow.name),
        scope_label: union_label(&union),
        workflow_id: Some(workflow.id.clone()),
        pins: Some(preview_pins(Some((&workflow).into()), &prompts, Some(&union))),
        ..Default::default()
    };
    let too_large_input = || {
        tool_error(
            "PREVIEW_TOO_LARGE",
            "The run input is too large to show the user in one approval card. Pass a smaller input (let a block read the bulk from a file or an earlier block).",
        )
    };
    let fits = |sections: &[ApprovalPreviewSection]| approval_preview_bytes(sections) <= TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES;
    // The definition that will run, in full: a card only opens for a workflow no grant covers, one this chat neither created nor was
    // granted (often the user's own, or an external client's).
    let children_join_grant = union_grantable(api, &union, &ctx.caller).await;
    let mut full = vec![run_fields.clone(), input_section.clone()];
    full.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions { children_join_grant }).await);
    full.extend(definition_sections(&workflow, &prompts, &dir, None));
    full.extend(problem_parts.clone());
    // Measured whole, as the executor measures the card. A grant covers the run only if it covers every sub-workflow it calls (§7.6).
    if fits(&full) {
        preview.sections = full;
        union_grant_fields(&union).apply_to(&mut preview);
        return Ok(preview);
    }
    // Over the cap. The input is the agent's and is never cut: when the definition alone would fit, the input is what is too large;
    // refused, the agent passes a smaller one.
    full.remove(1);
    if fits(&full) {
        return Err(too_large_input());
    }
    // The DEFINITION is too large to show: an outline the user is told to review in Workflows, the input whole, never grantable (nothing
    // shown, nothing standing).
    let blocks = workflow.nodes.iter().filter(|node| node.node_type() != WorkflowNodeType::Note);
    let outline: Vec<String> =
        blocks.map(|node| format!("{} · {}{}", node.node_type(), node.name, if node.disabled == Some(true) { " (disabled)" } else { "" })).collect();
    let mut compact = vec![
        ApprovalPreviewSection::Warning {
            level: ApprovalPreviewWarningLevel::Danger,
            text: "This workflow is too large to show here — open it in Workflows to review every block before approving.".to_owned(),
        },
        run_fields,
        input_section,
    ];
    compact.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions::default()).await);
    compact.push(titled_text("Blocks", if outline.is_empty() { "none".to_owned() } else { outline.join("\n") }));
    if !prompts.is_empty() {
        let prompt_row = |(id, prompt): (&String, &Option<_>)| match prompt {
            Some(prompt) => prompt_size_row(prompt),
            None => flagged_row(id, "missing — that block fails"),
        };
        compact.push(fields("Saved prompts its agents use", prompts.iter().map(prompt_row).collect()));
    }
    compact.extend(problem_parts);
    if !fits(&compact) {
        return Err(too_large_input());
    }
    preview.sections = compact;
    preview.ungrantable = Some(true);
    Ok(preview)
}

fn prompt_size_row(prompt: &ReferencedPrompt) -> ApprovalPreviewFieldRow {
    row(&prompt.title, format!("{} characters", str16::len(&prompt.body)))
}

async fn run_run_workflow(args: RunWorkflowArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let approval = ctx.approval.as_ref();
    let pins = approval.and_then(|approval| approval.pins.as_ref());
    let via = approval.map(|approval| approval.outcome);
    let workflow = read_workflow(api, &args.workflow_id).await?.workflow;
    verify_pins(api, pins, VerifyPinsOptions { current: Some((&workflow).into()), via, ..Default::default() }).await?;
    if workflow.revision != args.revision {
        return Err(revision_conflict(workflow.revision, args.revision).into());
    }
    // Tap the bus before starting, so a run that ends before the POST answers is still heard.
    let tap = args.wait.then(|| RunEndTap::new(api));
    // The engine refuses atomically, before any block starts, unless the workflow is still at this revision.
    let mut body = json!({ "expectedRevision": args.revision });
    if let Some(input) = args.input {
        body["input"] = input;
    }
    if args.force {
        body["force"] = true.into();
    }
    let res = api.request(DaemonMethod::Post, &workflow_routes::run(&args.workflow_id), with_body(body)).await?;
    if res.status >= 400 {
        let error = workflow_error(&res);
        if via.is_some() && error.code == "REVISION_CONFLICT" {
            return Err(stale_preview(&format!("The workflow changed {}; no run started.", passed_phrase(via))));
        }
        return Err(error.into());
    }
    let started = res.body;
    let skipped = truthy(&started, "skipped");
    let detail = truthy_text(&started, "skipDetail");
    let run_id = match json::get_str(&started, &["runId"]) {
        Some(run_id) if skipped.is_none() => run_id,
        _ => {
            let why = detail.map(|detail| format!(" ({detail})")).unwrap_or_default();
            let mut result = object(json!({ "runId": null, "skipped": skipped.cloned().unwrap_or_else(|| "overlap".into()) }));
            copy(&mut result, &started, &["skipDetail?"]);
            let message = format!(
                "Not run: a run of this workflow is already active{why} and its overlap policy skipped this one. Pass force:true to run anyway, or watch the active run (get_workflow_runs {{workflowId}})."
            );
            set(&mut result, "message", message);
            return Ok(result);
        }
    };
    // Defence in depth: the run froze the definition it started with. One that is not the revision asked for (or approved), or that
    // cannot be checked, is cancelled at once (fail closed).
    let first = read_run(api, run_id).await.unwrap_or_default();
    let ran = json::get_int(&first, &["definition", "revision"]);
    if ran != Some(args.revision) {
        return Err(refuse_started_run(api, run_id, args.revision, ran, via).await);
    }
    // The run froze its sub-workflows as it started: they must be the revisions the card (or the grant's check) pinned, or the run is
    // cancelled: what was approved is what runs.
    if let Some(pins) = pins {
        let frozen: Option<IndexMap<String, i64>> = json::get_object(&first, &["subWorkflowRevisions"])
            .map(|frozen| frozen.iter().filter_map(|(id, revision)| Some((id.clone(), json::int(revision)?))).collect());
        if let Some(child) = frozen_child_mismatch(pins, &args.workflow_id, frozen.as_ref()) {
            return Err(refuse_stale_child_run(api, run_id, &child, via).await);
        }
    }
    let Some(tap) = tap else {
        let mut result = object(json!({ "runId": run_id, "status": "started", "revision": args.revision }));
        if let Some(detail) = detail {
            set(&mut result, "queued", detail);
        }
        set(&mut result, "next", "get_workflow_runs {runId, waitSeconds} watches it; run_workflow with wait:true waits for the end.");
        return Ok(result);
    };
    // A gate that asks this chat (its launcher) ends the wait at once: the decision is this chat's to make.
    let launcher = ctx.caller.thread().map(|caller| caller.thread_id.as_str());
    let RunWait { run, ended, gate } = wait_for_run_end(api, &tap, run_id, args.timeout_seconds * 1_000, &ctx.signal, launcher).await?;
    if let Some(gate) = gate {
        let mut extra = object(json!({ "runId": run_id, "finished": false }));
        set(&mut extra, "waitingOnGate", gate_view(&gate, None));
        let next = format!(
            "The run waits for YOUR decision: {} — a comment is required; or hand it to the person: {}. Then get_workflow_runs {{runId, waitSeconds}} watches the rest.",
            decide_call(&gate, DECIDE_CHOICE),
            decide_call(&gate, r#""escalate": true, "comment": "<why>""#)
        );
        set(&mut extra, "next", next);
        return Ok(match run {
            Some(run) => run_view(&run, false, extra),
            None => extra,
        });
    }
    let Some(run) = run else {
        return Ok(object(json!({ "runId": run_id, "finished": false, "timedOut": true, "next": "get_workflow_runs {runId, waitSeconds} watches it." })));
    };
    let mut extra = object(json!({ "runId": run.get("id"), "finished": ended }));
    if !ended {
        set(&mut extra, "timedOut", true);
        set(&mut extra, "next", "Still running: get_workflow_runs {runId, waitSeconds} later, or cancel_workflow_run.");
    }
    Ok(run_view(&run, true, extra))
}

fn run_workflow() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "run_workflow".into(),
        title: "Run a workflow".into(),
        description: "Run the workflow now (works while disabled). input must fit its declared inputs (get_workflow). Returns runId; wait:true waits up to timeoutSeconds for the end and returns each block's status, error and output (capped). The overlap policy may skip it (skipped: \"overlap\"); force:true runs anyway. Agent blocks can take hours: prefer get_workflow_runs {runId, waitSeconds} later.".into(),
        input: z::shape([
            ("workflowId", workflow_id_arg()),
            ("revision", z::number().int().nonnegative().describe("From get_workflow: refused if the workflow changed since.")),
            ("input", z::unknown().optional().describe("JSON for the trigger: {{ trigger.input }}.")),
            ("wait", z::boolean().default(false)),
            ("timeoutSeconds", z::number().int().min(1).max(MAX_WAIT_SECONDS).default(300)),
            ("force", z::boolean().default(false)),
            ("reason", reason_arg()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Admin.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, async |args: RunWorkflowArgs, ctx: ScopeContext| stored_scope(&ctx, &args.workflow_id).await, run_run_workflow)
            .with_chat_note(ADMIN_NOTE)
            .with_chat_only_input(&["reason"])
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(run_card),
    )
}

/// A block's stdout/stderr window: the route answers plain text, `offset`/`max_bytes` in bytes of the log file.
async fn log_window(api: &dyn DaemonApi, run: &Value, block: &Value, stream: &str, offset: Option<i64>, room: i64) -> Result<Map<String, Value>> {
    let size = json::get_int(block, &["logs", if stream == "stdout" { "stdoutBytes" } else { "stderrBytes" }]).unwrap_or(0);
    // Default: the tail, where a failure is.
    let start = offset.unwrap_or_else(|| (size - room).max(0));
    let query = with_query([("stream", stream), ("offset", &start.to_string()), ("maxBytes", &room.to_string())]);
    let res = api.request(DaemonMethod::Get, &workflow_routes::node_log(text(run, "id"), text(block, "nodeId")), query).await?;
    if res.status >= 400 {
        return Err(workflow_error(&res).into());
    }
    // The in-process client parses a body that happens to be JSON (a log of one number): put it back as text.
    let (exact_text, raw) = match res.body {
        Value::String(text) => (true, text),
        Value::Null => (true, String::new()),
        body => (false, json::stringify(&body)),
    };
    let fitted = fit_json_bytes(&raw, room).text;
    // Secret values are replaced by «secret:NAME» (by the daemon, as stored): offsets then drift from the text's length.
    let exact = exact_text && !fitted.contains("«secret:");
    let next = start + if exact { fitted.len() as i64 } else { room };
    let mut window = object(json!({ "log": stream, "text": fitted, "offset": start, "logBytes": size }));
    if next < size {
        set(&mut window, "nextOffset", next);
        set(&mut window, "note", "The log continues: call again with outputOffset = nextOffset.");
    }
    if !exact {
        set(&mut window, "offsetsApproximate", true);
    }
    Ok(window)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunsArgs {
    workflow_id: Option<String>,
    run_id: Option<String>,
    node_id: Option<String>,
    log: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    output_offset: Option<i64>,
    before: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    limit: i64,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    wait_seconds: Option<i64>,
}

async fn runs_scope(args: RunsArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    match (&args.run_id, &args.workflow_id) {
        (Some(run_id), _) => run_home(&ctx, run_id, false).await,
        (None, Some(workflow_id)) => workflow_home(&ctx, workflow_id).await,
        (None, None) => Ok(ScopeClaim::default()),
    }
}

/// get_workflow_runs {workflowId}: its runs, newest first.
async fn list_runs(api: &dyn DaemonApi, args: RunsArgs) -> Result<Map<String, Value>> {
    let Some(workflow_id) = args.workflow_id else { return Err(invalid("Pass workflowId (its runs) or runId (one run).")) };
    let given = [
        ("nodeId", args.node_id.is_some()),
        ("log", args.log.is_some()),
        ("outputOffset", args.output_offset.is_some()),
        ("waitSeconds", args.wait_seconds.is_some()),
    ];
    let stray: Vec<&str> = given.into_iter().filter(|(_, given)| *given).map(|(key, _)| key).collect();
    if !stray.is_empty() {
        return Err(invalid(format!("{} need{} runId.", stray.join(", "), if stray.len() == 1 { "s" } else { "" })));
    }
    let limit = args.limit.to_string();
    let query = match &args.before {
        Some(before) => with_query([("limit", &limit), ("before", before)]),
        None => with_query([("limit", &limit)]),
    };
    let body = read(api, &workflow_routes::runs(&workflow_id), query).await?;
    let rows = list(&body, "runs").iter().map(run_summary_view).collect();
    let mut result = object(json!({ "runs": [], "before": body.get("before") }));
    fit_rows(&mut result, "runs", rows, Some("Runs past the size cap were left out: ask again with a smaller limit."));
    Ok(result)
}

async fn run_get_runs(args: RunsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let Some(run_id) = &args.run_id else { return list_runs(api, args).await };
    if args.log.is_some() && args.node_id.is_none() {
        return Err(invalid("log needs nodeId (the block whose log to read)."));
    }
    let mut run;
    let mut waited = Map::new();
    {
        // Tap the bus before the first read when waiting, so an end between the read and the wait is heard.
        let tap = args.wait_seconds.map(|seconds| (RunEndTap::new(api), seconds));
        run = read_run(api, run_id).await?;
        if let Some(workflow_id) = args.workflow_id.as_deref().filter(|id| *id != text(&run, "workflowId")) {
            let clip = |id| clip_text(id, MAX_ECHO_CHARS);
            let (id, of) = (clip(text(&run, "id")), clip(text(&run, "workflowId")));
            return Err(invalid(format!("Run {id} belongs to workflow {of}, not {}.", clip(workflow_id))));
        }
        if let Some((tap, seconds)) = tap {
            let active = run_active(&run);
            let mut ended = true;
            if active {
                let wait = wait_for_run_end(api, &tap, text(&run, "id"), seconds * 1_000, &ctx.signal, None).await?;
                ended = wait.ended;
                run = wait.run.unwrap_or(run);
            }
            set(&mut waited, "finished", ended);
            if !ended {
                set(&mut waited, "timedOut", true);
            }
        }
    }
    let Some(node_id) = &args.node_id else { return Ok(run_view(&run, true, waited)) };
    let block = find_block(&run, node_id)?;
    let mut result = waited;
    set(&mut result, "run", run_summary_view(&run));
    set(&mut result, "block", block_view(block));
    let room = OUTPUT_WINDOW_BYTES.min(WORKFLOW_RESULT_BUDGET - result_bytes(&result) - 200).max(1_000);
    if let Some(log) = &args.log {
        spread(&mut result, log_window(api, &run, block, log, args.output_offset, room).await?);
        return Ok(result);
    }
    let path = workflow_routes::node_output(text(&run, "id"), text(block, "nodeId"));
    let mut body = read(api, &path, DaemonRequestOptions::default()).await?;
    let Some(output) = body.get_mut("output").map(Value::take) else {
        set(&mut result, "output", Value::Null);
        set(&mut result, "note", "This block has no output.");
        return Ok(result);
    };
    let offset = args.output_offset.unwrap_or(0);
    if offset == 0 {
        let mut whole = result.clone();
        set(&mut whole, "output", &output);
        if result_bytes(&whole) <= WORKFLOW_RESULT_BUDGET {
            return Ok(whole);
        }
    }
    let window = output_window(&json::stringify(&output), offset, room);
    set(&mut result, "outputText", window.text);
    set(&mut result, "offset", window.offset);
    set(&mut result, "totalBytes", window.total_bytes);
    if let Some(next) = window.next_offset {
        set(&mut result, "nextOffset", next);
        set(&mut result, "note", "The output's JSON text continues: call again with outputOffset = nextOffset.");
    }
    Ok(result)
}

fn get_workflow_runs() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_workflow_runs".into(),
        title: "Watch a workflow's runs".into(),
        description: "Watch/debug runs. {workflowId}: runs, newest first. {runId}: each block's status, error, session and output (capped); waitSeconds waits for the end. {runId, nodeId}: a block's whole output (outputOffset pages), or its stdout/stderr log (default: the tail). Loops: passes per block, loops used/max. Secrets read «secret:NAME».".into(),
        input: z::shape([
            ("workflowId", z::string().min(1).optional().describe("List its runs.")),
            ("runId", z::string().min(1).optional().describe("One run.")),
            ("nodeId", z::string().min(1).optional().describe("One block (id or name).")),
            ("log", z::enum_(["stdout", "stderr"]).optional().describe("Read this log, not the output.")),
            ("outputOffset", z::number().int().min(0).optional().describe("Byte offset (the last nextOffset).")),
            ("before", z::string().min(1).optional().describe("Next page cursor.")),
            ("limit", z::number().int().min(1).max(50).default(20).describe("Runs per page.")),
            ("waitSeconds", z::number().int().min(1).max(MAX_WAIT_SECONDS).optional().describe("Wait this long for the run to end.")),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(OrquesterTool::new(spec, runs_scope, run_get_runs))
}

// Gates (spec 2026-11-10 §6.3, §8)

/// The route's refusal for a gate the calling chat is not assigned to, word for word.
fn not_this_chats_gate() -> rt::Error {
    refusal(403, json!({ "code": "GATE_NOT_DECIDER", "message": GATE_NOT_DECIDER_MESSAGE })).into()
}

/// The gate a decide call names: `gate_id`, else the gate block `node_name`'s (its waiting gate, else its latest). A chat's `node_name`
/// finds only a gate assigned to that chat (the claim names no project, so no card ever covers reading another run's gates): any other
/// outcome (no such run, block or gate, or another decider's) is the one not-the-decider refusal, so the call reveals nothing.
async fn gate_id_for(api: &dyn DaemonApi, args: &DecideArgs, caller: Option<&ThreadCaller>) -> Result<String> {
    if let Some(gate_id) = &args.gate_id {
        return Ok(gate_id.clone());
    }
    let Some(node_name) = &args.node_name else {
        return Err(invalid("Pass gateId (from the message, run_workflow or list_workflow_gates), or nodeName (the gate block's name)."));
    };
    let run = match read_run(api, &args.run_id).await {
        Err(error) if caller.is_some() && error.is::<ToolError>() => return Err(not_this_chats_gate()),
        run => run?,
    };
    let asked = |gate: &&Value| {
        let decides = |caller: &ThreadCaller| {
            matches!(json::get_str(gate, &["decider", "kind"]), Some("agent" | "launcher"))
                && json::get_str(gate, &["decider", "sessionId"]) == Some(&caller.thread_id)
        };
        [text(gate, "nodeName"), text(gate, "nodeId")].contains(&node_name.as_str()) && caller.is_none_or(decides)
    };
    let mut gates: Vec<&Value> = values(&run, "gates").filter(asked).collect();
    by_opening(&mut gates);
    match gates.iter().rfind(|gate| gate_waiting(gate)).or(gates.last()) {
        Some(gate) => Ok(text(gate, "gateId").to_owned()),
        None if caller.is_some() => Err(not_this_chats_gate()),
        None => {
            let (run, node) = (clip_text(&args.run_id, MAX_ECHO_CHARS), clip_text(node_name, MAX_ECHO_CHARS));
            Err(tool_error("GATE_NOT_FOUND", format!("Run {run} has no gate at \"{node}\". list_workflow_gates lists the waiting gates.")))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecideArgs {
    run_id: String,
    gate_id: Option<String>,
    node_name: Option<String>,
    choice: Option<String>,
    comment: Option<String>,
    escalate: Option<bool>,
}

async fn run_decide(args: DecideArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let escalate = args.escalate == Some(true);
    if !escalate && args.choice.is_none() {
        return Err(invalid("Pass choice (one of the gate's choice ids), or escalate: true with a comment."));
    }
    if escalate && args.choice.is_some() {
        return Err(invalid("Pass either choice or escalate, not both."));
    }
    let gate_id = gate_id_for(api, &args, ctx.caller.thread()).await?;
    let mut body = Map::new();
    if let Some(choice) = &args.choice {
        set(&mut body, "choice", choice);
    }
    if let Some(comment) = &args.comment {
        set(&mut body, "comment", comment);
    }
    if escalate {
        set(&mut body, "escalate", true);
    }
    let res = api.request(DaemonMethod::Post, &workflow_routes::gate_decide(&args.run_id, &gate_id), with_body(body.into())).await?;
    let res: Value = expect_workflow_ok(res)?;
    let gate = res.get("gate").unwrap_or(&Value::Null);
    let chat = !ctx.caller.is_external();
    let watch = format!("get_workflow_runs {{runId: {}, waitSeconds}} watches the run.", json::quote(text(gate, "runId")));
    let Some(decision) = truthy(&res, "decision") else {
        let mut result = object(json!({ "escalated": true }));
        copy(&mut result, gate, &["runId", "gateId"]);
        set(&mut result, "next", format!("The person decides now (they were notified).{}", if chat { " End your turn." } else { "" }));
        return Ok(result);
    };
    let choice = text(decision, "choice");
    let label = list(gate, "choices").iter().find(|c| text(c, "id") == choice).and_then(|c| json::get_str(c, &["label"])).unwrap_or(choice);
    if truthy(&res, "alreadyDecided").is_some() {
        let by = json::get_str(decision, &["decidedBy", "label"]).unwrap_or_default();
        let mut result = object(json!({ "alreadyDecided": true, "choice": choice, "decidedBy": by }));
        copy(&mut result, decision, &["decidedAt"]);
        copy_clipped(&mut result, decision, "comment", 1_000);
        let next = if chat { "End your turn." } else { &watch };
        set(&mut result, "next", format!("Nothing changed: \"{label}\" by {by} stands. {next}"));
        return Ok(result);
    }
    let mut result = object(json!({ "decided": true }));
    copy(&mut result, gate, &["runId", "gateId"]);
    set(&mut result, "choice", choice);
    let next = if chat { "End your turn now." } else { &watch };
    set(&mut result, "next", format!("Recorded: \"{label}\". The run continues on that choice. {next}"));
    Ok(result)
}

fn decide_gate() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "decide_workflow_gate".into(),
        title: "Decide a workflow gate".into(),
        description: "Decide a gate a workflow run waits on; the run follows that choice. The first decision wins (later: alreadyDecided). An agent decider must comment, or hand the gate to the person with escalate: true.".into(),
        input: z::shape([
            ("runId", z::string().min(1).describe("The gate's run.")),
            ("gateId", z::string().min(1).optional()),
            ("nodeName", z::string().min(1).optional().describe("Instead of gateId: the gate block.")),
            ("choice", z::string().min(1).optional()),
            ("comment", z::string().max(4_000).optional()),
            ("escalate", z::boolean().optional()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        // Act, and the claim names no project: the assigned decider is the daemon's record of the gate's own run (the reviewer's chat, or
        // `startedBy`), never an argument, so the gate opens no Admin or boundary card for it, a workflow-owned reviewer and a launcher in
        // another project included; every other chat is refused by the route (403 GATE_NOT_DECIDER), without a card. `writes` keeps the
        // existing refusal while the caller plans (spec 2026-11-10 §6.3).
        tier: Tier::Act.into(),
        annotations: MUTATING_IDEMPOTENT,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_: DecideArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() {
            return Ok(ScopeClaim::default());
        }
        Ok(ScopeClaim { reads: ScopeReads::Metadata, writes: true, ..Default::default() })
    };
    define_tool(
        OrquesterTool::new(spec, scope, run_decide)
            .with_chat_note("Only the chat assigned to the gate may decide it.")
            .with_external_note("Decides as the person."),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListGatesArgs {
    project: Option<String>,
    include_decided: bool,
}

async fn run_list_gates(args: ListGatesArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    // The argument, else (chat) the caller's own; `None`: every project.
    let path = project_path(&ctx, args.project.as_deref()).await?;
    let caller = ctx.caller.thread();
    // A gate that waits for the calling chat.
    let yours = |gate: &Value| {
        caller.is_some_and(|caller| json::get_str(gate, &["decider", "sessionId"]) == Some(&caller.thread_id))
            && gate_waiting(gate)
            && text(gate, "phase") == "agent"
    };
    let mut gates: Vec<Value> = vec![];
    // A chat bound to no project, naming none, lists only the gates that wait for it (below).
    if caller.is_none() || path.is_some() {
        let mut query = Map::new();
        if let Some(path) = &path {
            set(&mut query, "projectPath", path);
        }
        if args.include_decided {
            set(&mut query, "includeDecided", "1");
        }
        gates.extend_from_slice(list(&read(api, workflow_routes::GATES, query_of(query)).await?, "gates"));
    }
    if caller.is_some() && args.project.is_none() {
        // A chat also sees the gates that wait for it, wherever they are: it is their assigned decider.
        let everywhere = read(api, workflow_routes::GATES, DaemonRequestOptions::default()).await?;
        for gate in list(&everywhere, "gates") {
            let same = |known: &Value| ["runId", "gateId"].iter().all(|key| text(known, key) == text(gate, key));
            if yours(gate) && !gates.iter().any(same) {
                gates.push(gate.clone());
            }
        }
    }
    let now = (ctx.now)();
    let gate_row = |gate: &Value| {
        let mut row = gate_view(gate, Some(now));
        if yours(gate) {
            set(&mut row, "yours", true);
            set(&mut row, "call", decide_call(gate, DECIDE_CHOICE));
        }
        row
    };
    let mut result = Map::new();
    if fit_rows(&mut result, "gates", gates.iter().map(gate_row).collect(), None) {
        set(&mut result, "note", "Gates past the result size cap were left out: pass project to list fewer.");
    }
    let next = if gates.is_empty() { "No gate is waiting." } else { "decide_workflow_gate {runId, gateId, choice, comment} decides one." };
    set(&mut result, "next", next);
    Ok(result)
}

fn list_gates() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_workflow_gates".into(),
        title: "List workflow gates".into(),
        description: "Workflow gates waiting for a decision: run, block, question, choices, decider, age. includeDecided adds recent decided ones.".into(),
        input: z::shape([("project", z::string().optional()), ("includeDecided", z::boolean().default(false))]),
        audiences: both_audiences(),
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ListGatesArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() {
            return Ok(ScopeClaim::default());
        }
        Ok(reads_project(project_path(&ctx, args.project.as_deref()).await?))
    };
    define_tool(
        OrquesterTool::new(spec, scope, run_list_gates)
            .with_chat_note("Default: this chat's project, plus gates assigned to this chat.")
            .with_external_note("Without project: every project."),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunArgs {
    run_id: String,
}

async fn run_cancel(args: RunArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let res = api.request(DaemonMethod::Post, &workflow_routes::run_cancel(&args.run_id), DaemonRequestOptions::default()).await?;
    expect_workflow_ok::<Value>(res)?;
    let res = get(api, &workflow_routes::run_detail(&args.run_id)).await?;
    let mut result = object(json!({ "cancelRequested": true, "runId": args.run_id }));
    if let Some(run) = truthy(&res.body, "run").filter(|_| res.status < 400) {
        set(&mut result, "run", run_summary_view(run));
    }
    Ok(result)
}

fn cancel_run() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "cancel_workflow_run".into(),
        title: "Cancel a workflow run".into(),
        description: "Cancel an active run: running agents are interrupted and processes killed; the run ends cancelled. RUN_NOT_ACTIVE when it already ended.".into(),
        input: z::shape([("runId", z::string().min(1).describe("The run's id."))]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Act.into(),
        annotations: MUTATING_IDEMPOTENT,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: RunArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() { Ok(ScopeClaim::default()) } else { run_home(&ctx, &args.run_id, true).await }
    };
    define_tool(OrquesterTool::new(spec, scope, run_cancel))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListSecretsArgs {
    workflow_id: Option<String>,
}

/// The query that adds a workflow's own secrets to the global ones, or names whose secret a write is.
fn secrets_of(workflow_id: Option<&str>) -> DaemonRequestOptions {
    workflow_id.map(|id| with_query([("workflowId", id)])).unwrap_or_default()
}

async fn run_list_secrets(args: ListSecretsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let body = read(&*ctx.api, workflow_routes::SECRETS, secrets_of(args.workflow_id.as_deref())).await?;
    let secrets: Vec<_> = list(&body, "secrets").iter().map(|secret| pick(secret, &["name", "scope", "workflowId?", "updatedAt", "short?"])).collect();
    Ok(object(json!({ "secrets": secrets })))
}

fn list_secrets() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_workflow_secrets".into(),
        title: "List workflow secret names".into(),
        description: "Workflow secret NAMES (never values): the global ones, plus a workflow's own with workflowId. Blocks read one as {{ secrets.NAME }} (HTTP fields, shell env values) or secrets.NAME in code.".into(),
        input: z::shape([("workflowId", z::string().min(1).optional().describe("Also list this workflow's own secrets."))]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ListSecretsArgs, ctx: ScopeContext| {
        if ctx.caller.is_external() {
            return Ok(ScopeClaim::default());
        }
        match &args.workflow_id {
            None => Ok(ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() }),
            Some(workflow_id) => workflow_home(&ctx, workflow_id).await,
        }
    };
    define_tool(OrquesterTool::new(spec, scope, run_list_secrets))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSecretArgs {
    name: String,
    workflow_id: Option<String>,
    delete: bool,
    value: Option<String>,
}

async fn set_secret_scope(args: SetSecretArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if ctx.caller.is_external() {
        return Ok(ScopeClaim::default());
    }
    // A workflow's own secret feeds its blocks wherever they run: the workflow's union. A global one is global.
    match &args.workflow_id {
        None => Ok(ScopeClaim { writes: true, ..Default::default() }),
        Some(workflow_id) => stored_union_scope(&ctx, workflow_id).await,
    }
}

async fn set_secret_card(args: SetSecretArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let workflow = match &args.workflow_id {
        Some(workflow_id) => Some(read_workflow(api, workflow_id).await?.workflow),
        None => None,
    };
    let listed = api.request(DaemonMethod::Get, workflow_routes::SECRETS, secrets_of(workflow.as_ref().map(|workflow| workflow.id.as_str()))).await?;
    let names = if listed.status < 400 { list(&listed.body, "secrets") } else { &[] };
    let kind = if workflow.is_some() { "workflow" } else { "global" };
    let exists = names.iter().any(|secret| text(secret, "name") == args.name && text(secret, "scope") == kind);
    let action = match (args.delete, exists) {
        (true, true) => "delete it",
        (true, false) => "delete it (no such secret now)",
        (false, true) => "replace its value",
        (false, false) => "create it",
    };
    let scope_row = match &workflow {
        Some(workflow) => row("Scope", format!("Workflow \"{}\" ({}) only", workflow.name, workflow.id)),
        None => flagged_row("Scope", "Global — every workflow's blocks can read it"),
    };
    let mut rows = vec![row("Name", &args.name), scope_row, row("Action", action)];
    if !args.delete {
        let state = Some(ApprovalPreviewFieldState::Asked);
        rows.push(ApprovalPreviewFieldRow { state, ..row("Value", "typed by you below; the agent never sees it") });
    }
    let mut sections = vec![fields("Workflow secret", rows)];
    if args.delete {
        sections.push(caution(format!("Blocks that read {{{{ secrets.{} }}}} will fail or read nothing.", args.name)));
    }
    if let Some(workflow) = &workflow {
        let union = workflow_union(api, [workflow]).await?;
        sections.extend(union_sections(api, &union, &ctx.caller, UnionSectionsOptions::default()).await);
    }
    let agent = agent_label(&ctx.caller);
    let asks = if args.delete { "wants to delete" } else { "asks you to set" };
    Ok(ApprovalPreview {
        title: format!("{agent} {asks} the workflow secret {}", args.name),
        scope_label: workflow.map_or_else(|| "Global — every workflow".to_owned(), |workflow| format!("Workflow {}", workflow.name)),
        sections,
        secret_fields: (!args.delete).then(|| vec![ToolApprovalSecretField { key: SECRET_FIELD.to_owned(), label: format!("Value of {}", args.name) }]),
        ..Default::default()
    })
}

async fn run_set_secret(args: SetSecretArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let path = workflow_routes::secret(&args.name);
    let scoped = secrets_of(args.workflow_id.as_deref());
    let answer = |done: &str| {
        let mut result = Map::new();
        set(&mut result, done, true);
        set(&mut result, "name", &args.name);
        set(&mut result, "scope", if args.workflow_id.is_some() { "workflow" } else { "global" });
        if let Some(workflow_id) = &args.workflow_id {
            set(&mut result, "workflowId", workflow_id);
        }
        result
    };
    if args.delete {
        if args.value.is_some() {
            return Err(invalid("Pass value or delete: true, not both."));
        }
        expect_workflow_ok::<Value>(api.request(DaemonMethod::Delete, &path, scoped).await?)?;
        return Ok(answer("deleted"));
    }
    // A chat caller's value comes only from the card (D-11); an external caller's from its arguments.
    let external = ctx.caller.is_external();
    let typed = ctx.approval.as_ref().and_then(|approval| approval.secrets.as_ref()?.get(SECRET_FIELD));
    let Some(value) = (if external { args.value.as_ref() } else { typed }).filter(|value| !value.is_empty()) else {
        return Err(invalid(if external { "value is required unless delete: true." } else { "The approval card returned no value; nothing was set." }));
    };
    if value.len() > WORKFLOW_SECRET_MAX_VALUE_BYTES {
        return Err(invalid("A secret value is at most 64 KiB."));
    }
    let options = DaemonRequestOptions { body: Some(json!({ "value": value })), ..scoped };
    expect_workflow_ok::<Value>(api.request(DaemonMethod::Put, &path, options).await?)?;
    let mut result = answer("set");
    if str16::len(value) < 4 {
        set(&mut result, "warning", "Values under 4 characters are not redacted from stored outputs and logs.");
    }
    Ok(result)
}

fn set_secret() -> AnyOrquesterTool {
    let value = z::string().min(1).refine(|v| v.str().len() <= WORKFLOW_SECRET_MAX_VALUE_BYTES, "a secret value is at most 64 KiB");
    let spec = ToolSpec {
        name: "set_workflow_secret".into(),
        title: "Set a workflow secret".into(),
        description: "Create, replace or delete (delete:true) a workflow secret: a workflow's own with workflowId, else global. Write-only: the value is never shown again.".into(),
        input: z::shape([
            (
                "name",
                z::string()
                    .regex(&WORKFLOW_SECRET_NAME_PATTERN)
                    .message("a secret name is A-Z, 0-9 and _, starting with a letter (at most 64)")
                    .describe("e.g. JIRA_TOKEN"),
            ),
            ("workflowId", z::string().min(1).optional().describe("Scope it to this workflow; omit for a global secret.")),
            ("delete", z::boolean().default(false)),
            ("value", value.optional().describe("Required unless delete.")),
            ("reason", reason_arg()),
        ]),
        audiences: both_audiences(),
        toolset: ToolsetId::WorkflowAuthoring,
        tier: Tier::Admin.into(),
        annotations: DESTRUCTIVE,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, set_secret_scope, run_set_secret)
            .with_chat_note("You never see or send the value: the user types it into the approval card.")
            .with_external_note("The value you pass stays in your transcript and tool logs: prefer asking the user to set it in Orquester.")
            .with_chat_only_input(&["reason"])
            .with_external_only_input(&["value"])
            .with_admin_family(AdminFamily::WorkflowSecrets)
            .with_approval(set_secret_card),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        list_block_types(),
        list_workflows(),
        get_workflow(),
        create_workflow(),
        update_workflow(),
        delete_workflow(),
        preview_expression(),
        run_workflow(),
        get_workflow_runs(),
        cancel_run(),
        decide_gate(),
        list_gates(),
        list_secrets(),
        set_secret(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`), in spec §4 order: every call returns the same tools.
pub fn workflows_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
