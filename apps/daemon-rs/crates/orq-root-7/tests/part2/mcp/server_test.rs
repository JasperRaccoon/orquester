//! Port of apps/daemon/src/mcp/server.test.ts
use crate::support::{EmptyRegistry, InertSessions, LOCAL, NoAgentAccounts, REMOTE, body, call, server, session, ticks};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, Reply};
use orq_api_5::api_pkg::{AgentUsage, SessionSummary, UsageResponse, UsageWindow};
use orq_auth_1::auth::testing::test_auth_sessions;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse, ReadFileWindowResult};
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use orq_root_7::daemon_index::{Services, UsageReadings};
use rt::json::{Map, Value, to_value};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Spec §12's tools/list snapshot, a guard against drift: required params and annotations per tool. The annotations are spec §4.5's rules
/// spelled out literally, so a drifting constant fails here too. A read, a todo tool and a file tool touch only the daemon's own state
/// (`openWorldHint: false`); a tool that drives an agent keeps the default.
fn contract() -> Vec<(&'static str, &'static [&'static str], Value)> {
    let read = json!({ "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false });
    let write = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false });
    let write_idempotent = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true });
    let destroy = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true });
    // Destructive, and a retry is not harmless.
    let destroy_once = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false });
    // One tool for every write of the daemon's own lists (Task 12): the most dangerous is delete, and a toggle that flips is not idempotent.
    let closed_destroy_once = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false });
    /// Tools with the properties each requires, and the hints they share.
    type Row<'a> = (&'static [(&'static str, &'static [&'static str])], &'a Value);
    let rows: Vec<Row> = vec![
        (
            &[
                ("list_projects", &[]),
                ("list_agents", &[]),
                ("list_conversations", &[]),
                ("list_sessions", &[]),
                ("get_session", &["sessionId"]),
                ("get_turn_diff", &["sessionId"]),
                ("search_sessions", &["query"]),
                ("read_transcript", &["sessionId"]),
                ("read_tool_output", &["sessionId", "itemId"]),
                ("wait_for_session", &[]),
                ("get_usage", &[]),
                ("read_file", &["path"]),
                ("get_git_state", &["view"]),
                ("list_todos", &[]),
                ("list_saved_prompts", &[]),
                ("list_workflow_block_types", &[]),
                ("list_workflows", &[]),
                ("get_workflow", &["workflowId"]),
                ("preview_expression", &["workflowId"]),
                ("get_workflow_runs", &[]),
                ("list_workflow_gates", &[]),
                ("list_workflow_secrets", &[]),
                ("get_agent_profile", &[]),
                ("get_desktops", &[]),
                ("secret_files_status", &[]),
            ],
            &read,
        ),
        (
            &[
                // `project` is required of external callers in the tool (a chat's defaults to its own; one shared schema).
                ("create_session", &[]),
                // Thread lineage (spec 2026-10-14 §6): a retry forks again, and merges again. `sessionId` is required of external callers in the
                // tool (a chat's defaults to itself).
                ("fork_session", &[]),
                ("merge_back_session", &[]),
                ("send_message", &["sessionId"]),
                ("respond_to_request", &["sessionId"]),
                ("notify_user", &["title"]),
                // Automated workflows (workflows spec §8.3). run_workflow drives agents, so no tool that writes claims a closed world.
                ("create_workflow", &["name", "project", "nodes"]),
                ("update_workflow", &["workflowId", "revision", "ops"]),
                ("run_workflow", &["workflowId", "revision"]),
            ],
            &write,
        ),
        (
            &[
                ("update_session", &["sessionId"]),
                ("cancel_workflow_run", &["runId"]),
                // Gates (spec 2026-11-10 §8): a repeated decision answers alreadyDecided.
                ("decide_workflow_gate", &["runId"]),
            ],
            &write_idempotent,
        ),
        (
            &[
                ("delete_workflow", &["workflowId", "confirm"]),
                // Deletes too (delete: true), and replacing a value loses the old one.
                ("set_workflow_secret", &["name"]),
            ],
            &destroy,
        ),
        (
            &[
                // Interrupt, stop, compact, rewind, close: the most dangerous action names the hints (close and rewind discard); a retried
                // interrupt goes on to stop background work, so not idempotent.
                ("control_session", &["sessionId", "action"]),
                // A batch of changes (Task 11): its most dangerous action deletes, and a create is not idempotent. The writes change the agent
                // CLIs' own files, so no closed world is claimed.
                ("edit_agent_profile", &["agent", "changes"]),
                // Desktops (desktop tab spec §7.4): launching an app runs anything, and input can do anything an app lets a person do.
                ("control_desktop", &["action"]),
                ("desktop_action", &["desktopId", "action"]),
            ],
            &destroy_once,
        ),
        (&[("update_todos", &["action"]), ("update_saved_prompts", &["action"])], &closed_destroy_once),
    ];
    rows.into_iter().flat_map(|(tools, hints)| tools.iter().map(|(name, required)| (*name, *required, hints.clone())).collect::<Vec<_>>()).collect()
}

const ACCEPT: &str = "application/json, text/event-stream";
const BEARER: &str = "Bearer abc";

fn mcp_app(api: &Rc<FakeDaemonApi>) -> Fastify {
    let api = api.clone();
    let app = Fastify::new(FastifyOptions::default());
    register_mcp(&app, McpDeps::new(move |_| api.clone()));
    app
}

fn mcp_request(payload: &Value, authorization: &str) -> Inject {
    Inject::post("/mcp").header("accept", ACCEPT).header("authorization", authorization).json(payload)
}

async fn post_as(app: &Fastify, payload: Value, authorization: &str) -> Value {
    let response = app.inject(mcp_request(&payload, authorization)).await.unwrap();
    assert_eq!(response.status_code, 200, "{}", response.body());
    body(&response)
}
async fn post_mcp(app: &Fastify, payload: Value) -> Value {
    post_as(app, payload, BEARER).await
}

fn tool_call(id: i64, name: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
}
fn list_tools() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} })
}

/// The refusal's text, `INVALID_ARGUMENT: <message>` of a call its schema refused; its message.
#[track_caller]
fn invalid(answer: &Value) -> String {
    let result = &answer["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["code"], "INVALID_ARGUMENT");
    let message = result["structuredContent"]["message"].as_str().unwrap();
    assert_eq!(result["content"][0]["text"], format!("INVALID_ARGUMENT: {message}"));
    message.to_owned()
}

/// The ids of the sessions a `list_sessions` answered.
#[track_caller]
fn session_ids(answer: &Value) -> Vec<Value> {
    assert_eq!(answer["result"].get("isError"), None, "{answer}");
    answer["result"]["structuredContent"]["sessions"].as_array().unwrap().iter().map(|session| session["id"].clone()).collect()
}

/// The daemon as `list_sessions` reads it: these sessions, an empty registry, no account, no agent host.
fn api_with(sessions: Vec<SessionSummary>) -> Rc<FakeDaemonApi> {
    let ok = |body: Value| DaemonResponse { status: 200, body };
    FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/sessions", ok(to_value(&sessions)))
        .on(DaemonMethod::Get, "/api/registry", ok(json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [] })))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(json!({ "accounts": [], "defaults": {} })))
        .on(DaemonMethod::Get, "/api/agent/providers", DaemonResponse { status: 503, body: Value::Null })
}

/// tools/list pins every tool's required params and annotations (spec §12 snapshot)
#[rt::test]
async fn tools_list_pins_every_tools_required_params_and_annotations() {
    let app = mcp_app(&FakeDaemonApi::new());
    let list = post_mcp(&app, list_tools()).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let sorted = |required: Option<&Vec<Value>>| {
        let mut names: Vec<_> = required.into_iter().flatten().map(|name| name.as_str().unwrap().to_owned()).collect();
        names.sort();
        names
    };
    let actual: Map<String, Value> = tools
        .iter()
        .map(|tool| {
            let required = sorted(tool["inputSchema"]["required"].as_array());
            (tool["name"].as_str().unwrap().to_owned(), json!({ "required": required, "annotations": tool["annotations"] }))
        })
        .collect();
    let expected: Map<String, Value> = contract()
        .into_iter()
        .map(|(name, required, annotations)| {
            let required = sorted(json!(required).as_array());
            (name.to_owned(), json!({ "required": required, "annotations": annotations }))
        })
        .collect();
    for (name, entry) in &expected {
        assert_eq!(actual.get(name), Some(entry), "{name}");
    }
    assert_eq!(actual, expected);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{}", tool["name"]);
    }
    app.close().await.unwrap();
}

/// tools/list is generated from the catalog's external audience: each entry's _meta names its chat tier and toolset
#[rt::test]
async fn each_listed_tools_meta_names_its_chat_tier_and_toolset() {
    let app = mcp_app(&FakeDaemonApi::new());
    let list = post_mcp(&app, list_tools()).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let of = |name: &str| tools.iter().find(|tool| tool["name"] == name).expect(name)["_meta"].clone();
    let meta = |tier: &str, toolset: &str| json!({ "orquester/tier": tier, "orquester/toolset": toolset });
    assert_eq!(of("list_sessions"), meta("read", "core"));
    assert_eq!(of("create_workflow"), meta("admin", "workflow-authoring"));
    assert_eq!(of("control_desktop"), meta("admin", "desktops"));
    assert_eq!(of("update_todos"), meta("act", "notes"));
    assert!(tools.iter().all(|tool| tool["_meta"]["orquester/tier"].is_string()));
    app.close().await.unwrap();
}

/// a tool call returns structuredContent + text; a ToolError becomes isError with a code; the api is built with the caller's bearer
#[rt::test]
async fn a_tool_call_returns_structured_content_and_text_and_a_tool_error_its_code() {
    let api = api_with(vec![chat_summary()]);
    let seen_auth: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let seen = seen_auth.clone();
    let app = Fastify::new(FastifyOptions::default());
    register_mcp(
        &app,
        McpDeps::new(move |authorization| {
            seen.borrow_mut().push(authorization.map(str::to_owned));
            api.clone()
        }),
    );
    let listed = post_mcp(&app, tool_call(2, "list_sessions", json!({ "kind": "all" }))).await;
    assert_eq!(*seen_auth.borrow(), [Some(BEARER.to_owned())]);
    assert_eq!(session_ids(&listed)[0], "c1");
    let text = rt::json::parse(listed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["sessions"][0]["id"], "c1");
    let missing = &post_mcp(&app, tool_call(3, "get_session", json!({ "sessionId": "nope" }))).await["result"];
    assert_eq!(missing["isError"], true);
    assert_eq!(missing["structuredContent"]["code"], "SESSION_NOT_FOUND");
    assert!(missing["content"][0]["text"].as_str().unwrap().starts_with("SESSION_NOT_FOUND: "));
    app.close().await.unwrap();
}

/// each tool's zod defaults apply before run(): list_sessions {} answers with kind all, attention off
#[rt::test]
async fn each_tools_defaults_apply_before_it_runs() {
    let idle = json!({ "state": "idle", "attention": null, "lastOutputAt": null, "needsAttentionAt": null });
    let quiet = |mut summary: SessionSummary| {
        summary.activity = Some(rt::json::from_value(idle.clone()).unwrap());
        summary
    };
    let mut chat = to_value(&quiet(chat_summary()));
    let shell = json!({ "id": "t9", "kind": "shell", "refId": "bash", "title": "bash", "order": 2 });
    chat.as_object_mut().unwrap().extend(shell.as_object().unwrap().clone());
    let app = mcp_app(&api_with(vec![quiet(chat_summary()), session(chat)]));
    let answer = post_mcp(&app, tool_call(4, "list_sessions", json!({}))).await;
    // Without the defaults `kind` would be missing, which drops every chat tab (only t9 would come back).
    assert_eq!(session_ids(&answer), ["c1", "t9"]);
    app.close().await.unwrap();
}

/// arguments a tool's schema refuses answer the §4.5 envelope: isError, INVALID_ARGUMENT, one line naming the fields
#[rt::test]
async fn arguments_a_tools_schema_refuses_answer_one_line_naming_the_fields() {
    let app = mcp_app(&FakeDaemonApi::new());
    let bad = post_mcp(&app, tool_call(11, "read_transcript", json!({ "sessionId": "c1", "maxChars": 1, "turns": "three" }))).await;
    let message = invalid(&bad);
    for named in ["read_transcript", "turns: ", "maxChars: "] {
        assert!(message.contains(named), "{message}");
    }
    assert!(!message.contains('\n'), "one line");
    let missing = post_mcp(&app, tool_call(12, "get_session", json!({}))).await;
    assert!(invalid(&missing).contains("sessionId"));
    app.close().await.unwrap();
}

/// an argument name the tool does not take is refused and named, never dropped: a misspelled optional argument cannot take its default
#[rt::test]
async fn an_argument_name_the_tool_does_not_take_is_refused_and_named() {
    let api = FakeDaemonApi::new();
    let app = mcp_app(&api);
    // `planmode` for `planMode`: stripped, the message would have gone out WITHOUT plan mode and the caller never known.
    let bad = post_mcp(&app, tool_call(40, "send_message", json!({ "sessionId": "c1", "text": "plan the migration", "planmode": true }))).await;
    assert!(invalid(&bad).contains("planmode"));
    assert!(api.calls.borrow().is_empty(), "refused before the tool ran: nothing was read, nothing was sent");
    // Every unknown key is named, in one issue; the known keys beside them do not save the call.
    let several = post_mcp(&app, tool_call(41, "wait_for_session", json!({ "sessionid": "c1", "timeout": 5, "timeoutSeconds": 1 }))).await;
    let message = invalid(&several);
    assert!(message.contains("sessionid") && message.contains("timeout"), "{message}");
    // A 2 MiB key is named capped, as every refused field is.
    let mut arguments = json!({ "sessionId": "c1" });
    arguments["k".repeat(2 * 1024 * 1024)] = json!(1);
    let huge = invalid(&post_mcp(&app, tool_call(42, "get_session", arguments)).await);
    assert!(huge.len() < 380, "{} characters", huge.len());
    assert!(huge.contains('k'));
    assert!(api.calls.borrow().is_empty(), "no tool ran for any of them");
    app.close().await.unwrap();
}

/// over the wire, a 2 MiB enum value is refused in a short INVALID_ARGUMENT, not a 2 MiB one
#[rt::test]
async fn a_two_mib_enum_value_is_refused_in_a_short_answer() {
    let app = mcp_app(&FakeDaemonApi::new());
    let include = json!({ "sessionId": "c1", "include": ["y".repeat(2 * 1024 * 1024)] });
    let message = invalid(&post_mcp(&app, tool_call(18, "read_transcript", include)).await);
    assert!(message.len() < 380, "{} characters", message.len());
    assert!(message.contains("include.0"), "{message}");
    app.close().await.unwrap();
}

/// a call without an arguments object is a call with none: the defaults apply
#[rt::test]
async fn a_call_without_an_arguments_object_is_a_call_with_none() {
    let app = mcp_app(&api_with(vec![chat_summary()]));
    let call = json!({ "jsonrpc": "2.0", "id": 13, "method": "tools/call", "params": { "name": "list_sessions" } });
    assert_eq!(session_ids(&post_mcp(&app, call).await), ["c1"]);
    app.close().await.unwrap();
}

/// an unknown tool's name is quoted capped: a 2 MiB name gets a short −32602, not a 2 MiB one
#[rt::test]
async fn an_unknown_tools_name_is_quoted_capped() {
    let app = mcp_app(&FakeDaemonApi::new());
    let answer = post_mcp(&app, tool_call(19, &"t".repeat(2 * 1024 * 1024), json!({}))).await;
    assert_eq!(answer.get("result"), None);
    assert_eq!(answer["error"]["code"], -32602);
    assert!(answer["error"]["message"].as_str().unwrap().len() < 300);
    app.close().await.unwrap();
}

/// the route takes a 2 MiB tools/call — its own 16 MiB body limit, past Fastify's 1 MiB default
#[rt::test]
async fn the_route_takes_a_two_mib_tools_call() {
    let api = FakeDaemonApi::new();
    let seen = Rc::new(Cell::new(0));
    let read = seen.clone();
    // read_file reads through DaemonApi's read_file_range (unified MCP Task 9).
    api.optional.borrow_mut().list_directory = Some(Rc::new(|_| {
        Box::pin(async { Ok(rt::json::from_value(json!({ "path": "/w", "entries": [], "truncated": false })).unwrap()) })
    }));
    api.optional.borrow_mut().read_file_range = Some(Rc::new(move |path, _| {
        read.set(path.len());
        Box::pin(async { Ok(ReadFileWindowResult { path: "/w/a.txt".into(), ..Default::default() }) })
    }));
    let app = mcp_app(&api);
    let big = "p".repeat(2 * 1024 * 1024);
    let answer = post_mcp(&app, tool_call(15, "read_file", json!({ "path": big }))).await;
    assert_eq!(answer["result"].get("isError"), None);
    assert_eq!(seen.get(), big.len(), "the whole argument arrived");
    app.close().await.unwrap();
}

/// a client that disconnects aborts the request's signal: a wait lets go of the bus at once, not at its timeout
#[rt::test(paused)]
async fn a_client_that_disconnects_aborts_the_requests_signal() {
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json!([]) });
    let app = mcp_app(&api);
    let raw: Rc<RefCell<Option<Reply>>> = Rc::default();
    let kept = raw.clone();
    app.on_request(move |_request, reply| {
        kept.replace(Some(reply));
        async { Ok(()) }
    });
    let began = rt::time::now_ms();
    let answered = rt::spawn(app.inject(mcp_request(&tool_call(16, "wait_for_session", json!({ "timeoutSeconds": 5 })), BEARER)));
    for _ in 0..200 {
        if api.listener_count() > 0 {
            break;
        }
        ticks(1).await;
    }
    assert_eq!(api.listener_count(), 1, "the wait is on the bus");
    raw.take().unwrap().raw().destroy(); // the client goes away: the response closes before it finished
    assert!(answered.await.is_err(), "closed");
    ticks(10).await;
    assert_eq!(api.listener_count(), 0, "the close aborted the wait");
    assert!(rt::time::now_ms() - began < 5_000, "not at its timeout");
    app.close().await.unwrap();
}

/// a client already gone when the route runs gets nothing done for it: its 'close' has fired and will not fire again
#[rt::test]
async fn a_client_already_gone_when_the_route_runs_gets_nothing_done_for_it() {
    let built = Rc::new(Cell::new(0));
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json!([]) });
    let app = Fastify::new(FastifyOptions::default());
    let (count, answers) = (built.clone(), api.clone());
    register_mcp(
        &app,
        McpDeps::new(move |_| {
            count.set(count.get() + 1);
            answers.clone()
        }),
    );
    app.pre_handler(|_request, reply| async move {
        reply.raw().destroy();
        ticks(1).await; // the response's 'close' is emitted here, before the route could listen for it
        Ok(())
    });
    let answered = app.inject(mcp_request(&tool_call(17, "wait_for_session", json!({ "timeoutSeconds": 1 })), BEARER)).await;
    assert!(answered.is_err(), "closed");
    ticks(20).await;
    assert_eq!(built.get(), 0, "no server built, no tool run");
    assert_eq!(api.listener_count(), 0, "no wait left behind that nothing would ever abort");
    app.close().await.unwrap();
}

/// GET and DELETE /mcp answer 405 with Allow: POST
#[rt::test]
async fn get_and_delete_mcp_answer_405_with_allow_post() {
    let app = mcp_app(&FakeDaemonApi::new());
    for method in ["GET", "DELETE"] {
        let res = call(&app, method, "/mcp").await;
        assert_eq!(res.status_code, 405);
        assert_eq!(res.header("allow"), Some("POST"));
    }
    app.close().await.unwrap();
}

/// POST /mcp answers 406 unless Accept lists both application/json and text/event-stream
#[rt::test]
async fn post_mcp_answers_406_unless_accept_lists_both_types() {
    let app = mcp_app(&FakeDaemonApi::new());
    let res = app.inject(Inject::post("/mcp").header("accept", "application/json").json(&list_tools())).await.unwrap();
    assert_eq!(res.status_code, 406);
    app.close().await.unwrap();
}

// The daemon's own mount, driven through `inject` only: nothing listens.
const ROOT: &str = "/nonexistent-orquester-mcp-test";

/// The usage it answers, and whether each read was forced.
#[derive(Default)]
struct Usage {
    calls: RefCell<Vec<bool>>,
}
#[async_trait(?Send)]
impl UsageReadings for Usage {
    async fn snapshot(&self, force: bool) -> UsageResponse {
        self.calls.borrow_mut().push(force);
        let session = Some(UsageWindow { percent: 51.0, ..Default::default() });
        UsageResponse { agents: vec![AgentUsage { id: "claude".into(), available: true, session, ..Default::default() }] }
    }
}

/// the daemon mounts /mcp on the HTTP transport behind the bearer hook, and every tool's daemon call carries the caller's bearer
#[rt::test]
async fn the_daemon_mounts_mcp_behind_the_bearer_hook_and_every_daemon_call_carries_the_bearer() {
    let auth = test_auth_sessions().await;
    let usage = Rc::new(Usage::default());
    let services = Services {
        auth_sessions: Some(auth.auth_sessions.clone()),
        sessions: Some(InertSessions::listing(vec![chat_summary()])),
        registry: Some(Rc::new(EmptyRegistry)),
        agent_accounts: Some(Rc::new(NoAgentAccounts)),
        usage: Some(usage.clone()),
        ..Default::default()
    };
    let app = server(ROOT, services, REMOTE);
    let anonymous = app.inject(Inject::post("/mcp").header("accept", ACCEPT).json(&list_tools())).await.unwrap();
    assert_eq!(anonymous.status_code, 401);
    assert_eq!(body(&anonymous)["code"], "UNAUTHORIZED");
    let wrong = app.inject(mcp_request(&list_tools(), "Bearer d3Jvbmc6d3Jvbmc=")).await.unwrap();
    assert_eq!(wrong.status_code, 401);
    let get = app.inject(Inject::get("/mcp").header("authorization", auth.bearer.as_str())).await.unwrap();
    assert_eq!(get.status_code, 405);

    // Each call below reaches the real routes through InjectDaemonApi; without the forwarded bearer they would answer 401.
    let sessions = post_as(&app, tool_call(3, "list_sessions", json!({})), &auth.bearer).await;
    assert_eq!(session_ids(&sessions), ["c1"]);
    let answer = post_as(&app, tool_call(4, "get_usage", json!({})), &auth.bearer).await;
    assert_eq!(answer["result"].get("isError"), None, "{answer}");
    assert_eq!(*usage.calls.borrow(), [false]);
    assert_eq!(answer["result"]["structuredContent"]["agents"][0]["id"], "claude");
    app.close().await.unwrap();
}

/// the unix-socket transport never serves /mcp
#[rt::test]
async fn the_unix_socket_transport_never_serves_mcp() {
    let app = server(ROOT, Services::default(), LOCAL);
    let res = app.inject(Inject::post("/mcp").header("accept", ACCEPT).json(&list_tools())).await.unwrap();
    assert_eq!(res.status_code, 404);
    assert_eq!(call(&app, "GET", "/mcp").await.status_code, 404);
    app.close().await.unwrap();
}
