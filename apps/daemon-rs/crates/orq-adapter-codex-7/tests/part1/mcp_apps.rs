//! Port of apps/daemon/src/agent-host/adapters/codex/mcp-apps.test.ts
//!
//! MCP Apps (spec 2026-10-14 §3), against the scripted mock peer: the extension declared at `initialize`, a completed call's `ui://` resource
//! captured through `mcpServer/resource/read` and written on the call's row, the frames after it held in order, a capture that fails or is cut
//! short by the exit, the app's own requests and the model context.
//!
//! Every wait is on an event or a frame, never a sleep.
use crate::support::{Cleanups, Rig, agent_message, find, frame, methods, params, rig};
use indexmap::IndexMap;
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::CodexSessionToolsLaunch;
use orq_adapter_codex_5::agent_host::adapters::codex::session::{CodexSendTurnInput, CodexSessionToolsGrant};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockConfig, MockMcpAppContents, MockMcpApps, MockTurnScript};
use orq_agent_host_boxes_1::agent_host::adapter::{McpAppCallToolInput, McpAppReadResourceInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEventType, mcp_app_reference_of_activity_payload};
use rt::json;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const STORED_ID: &str = "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
const APP_HTML: &str = "<!doctype html><h1>widget</h1>";
const READ: &str = "mcpServer/resource/read";

/// A session over a mock whose `mcpServer/resource/read` answers `contents`.
fn app_rig(cleanups: &mut Cleanups, contents: Option<MockMcpAppContents>) -> Rc<Rig> {
    let mcp_apps = contents.map(|contents| MockMcpApps { contents: Some(contents), tools: None });
    rig(cleanups, MockConfig { mcp_apps, ..MockConfig::turns([]) }, STORED_ID, |_| {})
}
fn page(contents: Value) -> Option<MockMcpAppContents> {
    Some(MockMcpAppContents::Contents(vec![contents]))
}
fn tools_grant(url: &str, instructions: &str) -> Option<CodexSessionToolsGrant> {
    let launch = CodexSessionToolsLaunch { url: url.to_owned(), instructions: instructions.to_owned(), ..Default::default() };
    Some(CodexSessionToolsGrant { launch, revoke: Rc::new(|| {}) })
}

fn app_call(overrides: Value) -> Value {
    let mut call = json!({
        "type": "mcpToolCall", "id": "call-app-1", "server": "apps", "tool": "show_widget", "status": "completed", "arguments": { "n": 1 },
        "appContext": { "connectorId": "apps", "linkId": null, "resourceUri": "ui://apps/widget.html", "appName": null, "actionName": null },
        "pluginId": null, "readOnlyHint": true,
        "result": { "content": [{ "type": "text", "text": "shown" }], "structuredContent": { "n": 1 }, "_meta": null },
        "error": null, "durationMs": 5
    });
    json::spread(call.as_object_mut().unwrap(), &overrides);
    call
}
/// The `appContext` of the page `ui://orquester/page.html`.
fn orquester_page() -> Value {
    json!({ "connectorId": "orquester", "linkId": null, "resourceUri": "ui://orquester/page.html", "appName": null, "actionName": null })
}

impl Rig {
    async fn item_completed(&self, item: Value, turn_id: &str, at: i64) {
        self.notify("item/completed", json!({ "item": item, "threadId": self.codex_thread(), "turnId": turn_id, "completedAtMs": at })).await;
    }
}
fn completed_call(events: &[Value], item_id: &str) -> Option<usize> {
    find(events, "item.completed", item_id)
}
/// The `data` of an item's completion.
fn data_of(events: &[Value], item_id: &str) -> Value {
    events[completed_call(events, item_id).unwrap()]["payload"]["data"].clone()
}

/// captures a completed call's resource onto its row, ahead of what came after it
#[rt::test]
async fn captures_a_completed_calls_resource_onto_its_row() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(
        &mut cleanups,
        page(json!({
            "uri": "ui://apps/widget.html", "mimeType": "text/html;profile=mcp-app", "text": APP_HTML,
            "_meta": { "ui": { "csp": { "connectDomains": ["https://api.example.com"] }, "prefersBorder": true } }
        })),
    );
    r.session.start().await.unwrap();
    let extension = &params(&r.server, "initialize")["capabilities"]["extensions"]["io.modelcontextprotocol/ui"];
    assert_eq!(*extension, json!({ "mimeTypes": ["text/html;profile=mcp-app"] }));
    r.item_completed(app_call(json!({})), "turn-x", 1).await;
    r.item_completed(agent_message("msg-after", "after the app"), "turn-x", 2).await;
    r.completed("msg-after").await;

    // The originating call names the app Codex reads the resource for.
    let read = json!({ "threadId": r.codex_thread(), "originCallId": "call-app-1", "server": "apps", "uri": "ui://apps/widget.html" });
    assert_eq!(params(&r.server, READ), read);
    {
        let stored = r.stored.borrow();
        assert_eq!(stored.len(), 1);
        let (_, attachment) = &stored[0];
        assert_eq!((&*attachment.name, &*attachment.mime_type), ("show_widget.html", "text/html"));
        assert!(attachment.bytes.starts_with("<!doctype html><meta http-equiv=\"Content-Security-Policy\""), "{}", attachment.bytes);
        assert!(attachment.bytes.contains("connect-src https://api.example.com"), "{}", attachment.bytes);
    }

    let events = r.seen();
    let data = data_of(&events, "call-app-1");
    assert_eq!(
        data["mcpApp"],
        json!({
            "attachmentId": STORED_ID, "server": "apps", "tool": "show_widget", "resourceUri": "ui://apps/widget.html",
            "csp": { "connectDomains": ["https://api.example.com"] }, "prefersBorder": true
        })
    );
    // The app replays the call's result: it is kept for an app's call.
    assert_eq!(data["result"], json!({ "content": [{ "type": "text", "text": "shown" }], "structuredContent": { "n": 1 }, "_meta": null }));
    assert!(completed_call(&events, "call-app-1") < completed_call(&events, "msg-after"), "the call's row keeps its place before the later frame");
    cleanups.run().await;
}

/// another tool sharing the resource gets its own reference from the cached snapshot
#[rt::test]
async fn another_tool_sharing_the_resource_gets_its_own_reference() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(&mut cleanups, page(json!({ "uri": "ui://apps/widget.html", "mimeType": "text/html;profile=mcp-app", "text": APP_HTML })));
    r.session.start().await.unwrap();
    r.item_completed(app_call(json!({})), "t", 1).await;
    r.completed("call-app-1").await;
    r.item_completed(app_call(json!({ "id": "call-other", "tool": "edit_widget" })), "t", 2).await;
    let other = r.completed("call-other").await;
    assert_eq!(methods(&r.server).iter().filter(|method| *method == READ).count(), 1, "the snapshot is shared");
    assert_eq!(r.stored.borrow().len(), 1, "the cached resource is stored once");
    let data = &other["payload"]["data"];
    assert_eq!(data["mcpApp"]["attachmentId"], STORED_ID);
    assert_eq!(data["mcpApp"]["tool"], "edit_widget");
    // The row's own-call check accepts it, so the app renders and its requests resolve.
    let reference = mcp_app_reference_of_activity_payload(&json!({ "itemType": "mcp_tool_call", "data": data }));
    assert_eq!(json::to_value(&reference), data["mcpApp"]);
    cleanups.run().await;
}

/// a resource that is no app leaves an ordinary row, still in order
#[rt::test]
async fn a_resource_that_is_no_app_leaves_an_ordinary_row() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(&mut cleanups, page(json!({ "uri": "ui://apps/widget.html", "mimeType": "text/plain", "text": "no" })));
    r.session.start().await.unwrap();
    r.item_completed(app_call(json!({})), "turn-x", 1).await;
    r.item_completed(agent_message("msg-after", "x"), "turn-x", 2).await;
    r.completed("msg-after").await;
    let events = r.seen();
    assert_eq!(data_of(&events, "call-app-1").get("mcpApp"), None);
    assert!(r.stored.borrow().is_empty());
    assert!(r.logs.borrow().iter().any(|entry| entry.level == "warn" && entry.message.contains("no app document")));
    assert!(completed_call(&events, "call-app-1") < completed_call(&events, "msg-after"));
    cleanups.run().await;
}

/// a call without a ui:// resource and a failed call are never captured
#[rt::test]
async fn a_call_without_a_ui_resource_and_a_failed_call_are_never_captured() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(&mut cleanups, None);
    r.session.start().await.unwrap();
    r.item_completed(app_call(json!({ "id": "plain", "appContext": null })), "t", 1).await;
    r.item_completed(app_call(json!({ "id": "failed", "status": "failed", "result": null, "error": { "message": "boom" } })), "t", 1).await;
    r.completed("failed").await;
    assert_eq!(frame(&r.server, READ), None);
    // Not an app's call: its result stays dropped, as every other server's.
    let plain = data_of(&r.seen(), "plain");
    assert!(plain.is_object() && plain.get("result").is_none(), "{plain}");
    cleanups.run().await;
}

/// a session tool's call is never an app, even one naming a ui:// resource; its result is still kept
#[rt::test]
async fn a_session_tools_call_is_never_an_app() {
    let mut cleanups = Cleanups::default();
    // A thread with Orquester's server registered (a grant): `orquester` is ours.
    let r = rig(&mut cleanups, MockConfig::turns([]), STORED_ID, |options| options.session_tools = tools_grant("http://127.0.0.1:9/mcp", ""));
    r.session.start().await.unwrap();
    let reference = json!({ "htmlRender": { "attachmentId": STORED_ID, "title": "Chart", "height": 420 } });
    let session_tool_call = app_call(json!({
        "id": "session-tool", "server": "orquester", "tool": "html_render", "appContext": orquester_page(),
        "result": { "content": [{ "type": "text", "text": json::stringify(&reference) }], "structuredContent": reference, "_meta": null }
    }));
    r.item_completed(session_tool_call, "t", 1).await;
    r.item_completed(agent_message("msg-after", "x"), "t", 2).await;
    r.completed("msg-after").await;
    assert_eq!(frame(&r.server, READ), None, "never read");
    assert!(r.stored.borrow().is_empty());
    let data = data_of(&r.seen(), "session-tool");
    assert_eq!(data.get("mcpApp"), None);
    // Task 1's rule stands: the session tool's result carries its reference.
    assert_eq!(data["result"]["structuredContent"], reference);
    cleanups.run().await;
}

/// without a grant no live row is Orquester's: a user's own `orquester` MCP App is captured like any other
#[rt::test]
async fn without_a_grant_a_users_own_orquester_app_is_captured() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(&mut cleanups, page(json!({ "uri": "ui://orquester/page.html", "mimeType": "text/html;profile=mcp-app", "text": "<p>mine</p>" })));
    r.session.start().await.unwrap();
    let user_app = app_call(json!({ "id": "user-orquester", "server": "orquester", "tool": "show", "appContext": orquester_page() }));
    r.item_completed(user_app, "t", 1).await;
    let completed = r.completed("user-orquester").await;
    assert_eq!(completed["payload"]["data"]["sessionToolsServer"], false, "never Orquester's");
    assert!(frame(&r.server, READ).is_some(), "its app resource is read");
    cleanups.run().await;
}

/// the session's end lets go of a capture in flight: the call completes plain before the exit
#[rt::test]
async fn the_sessions_end_lets_go_of_a_capture_in_flight() {
    let mut cleanups = Cleanups::default();
    let r = app_rig(&mut cleanups, Some(MockMcpAppContents::Hang));
    r.session.start().await.unwrap();
    r.item_completed(app_call(json!({})), "turn-x", 1).await;
    assert_eq!(completed_call(&r.seen(), "call-app-1"), None, "the completion waits for its capture");
    r.stop().await;
    r.events.wait_for_type(RuntimeEventType::SessionExited).await.unwrap();
    let events = r.seen();
    let index = completed_call(&events, "call-app-1").expect("the completion was written");
    let data = data_of(&events, "call-app-1");
    assert!(data.is_object() && data.get("mcpApp").is_none(), "{data}");
    assert!(index < events.iter().position(|event| event["type"] == "session.exited").unwrap(), "before the exit");
    assert!(r.stored.borrow().is_empty());
    cleanups.run().await;
}

/// an app's requests go through the live session to its server
#[rt::test]
async fn an_apps_requests_go_through_the_live_session() {
    let mut cleanups = Cleanups::default();
    let tools = json!({
        "show_widget": {
            "name": "show_widget", "title": "Show widget", "inputSchema": { "type": "object" }, "annotations": { "readOnlyHint": true },
            "_meta": { "ui": { "resourceUri": "ui://apps/widget.html", "visibility": ["model", "app"] } }
        },
        "reset": { "name": "reset", "inputSchema": { "type": "object" }, "annotations": {} }
    });
    let data = json!({ "uri": "ui://apps/data.json", "mimeType": "application/json", "text": "{}" });
    let mcp_apps = MockMcpApps { contents: page(data.clone()), tools: tools.as_object().cloned() };
    let r = rig(&mut cleanups, MockConfig { mcp_apps: Some(mcp_apps), ..MockConfig::turns([]) }, STORED_ID, |_| {});
    r.session.start().await.unwrap();
    let tools = r.session.mcp_list_tools("apps").await.unwrap();
    let listed: Vec<_> = tools.iter().map(|tool| (&*tool.name, tool.title.as_deref(), tool.read_only)).collect();
    assert_eq!(listed, [("show_widget", Some("Show widget"), true), ("reset", None, false)]);
    assert!(r.session.mcp_list_tools("other").await.unwrap().is_empty());
    // `tool-info` then `call-tool` list the same server: the second is the cache's.
    r.session.mcp_list_tools("apps").await.unwrap();
    assert_eq!(methods(&r.server).iter().filter(|method| *method == "mcpServerStatus/list").count(), 2, "apps once, other once");
    let arguments = json!({ "hard": true });
    let call = McpAppCallToolInput { server: "apps".to_owned(), tool: "reset".to_owned(), arguments: arguments.as_object().cloned().unwrap() };
    let result = r.session.mcp_call_tool(call).await.unwrap();
    let expected = json!({ "content": [{ "type": "text", "text": "called reset" }], "structuredContent": { "arguments": arguments } });
    assert_eq!(json::to_value(&result), expected);
    let expected = json!({ "threadId": r.codex_thread(), "server": "apps", "tool": "reset", "arguments": arguments });
    assert_eq!(params(&r.server, "mcpServer/tool/call"), expected);
    let read = McpAppReadResourceInput { server: "apps".to_owned(), uri: "ui://apps/data.json".to_owned() };
    assert_eq!(r.session.mcp_read_resource(read).await.unwrap().contents, [data]);
    cleanups.run().await;
}

/// an app's model context updates between turns as untrusted context beside the session tools
#[rt::test]
async fn an_apps_model_context_updates_between_turns() {
    let mut cleanups = Cleanups::default();
    let contexts = Rc::new(RefCell::new(IndexMap::from([("mcp-app:item-1".to_owned(), "initial app view".to_owned())])));
    let r = rig(&mut cleanups, MockConfig::turns([MockTurnScript::text("ok")]), STORED_ID, |options| {
        let contexts = contexts.clone();
        options.app_context = Some(Rc::new(move || contexts.borrow().clone()));
        options.session_tools = tools_grant("http://127.0.0.1:1/mcp", "Orquester tools block");
    });
    r.session.start().await.unwrap();
    r.session.send_turn(CodexSendTurnInput::text("first")).await.unwrap();
    r.events.wait_for_type(RuntimeEventType::TurnCompleted).await.unwrap();
    let update = "MCP app apps/show_widget (mcp-app:item-1):\nboard has 3 cards";
    contexts.borrow_mut().insert("mcp-app:item-1".to_owned(), update.to_owned());
    r.session.send_turn(CodexSendTurnInput::text("second")).await.unwrap();
    let starts = r.server.received().unwrap().into_iter().filter(|frame| frame.method.as_deref() == Some("turn/start"));
    let contexts: Vec<Value> = starts.map(|frame| frame.params.unwrap()["additionalContext"].clone()).collect();
    let context = |view: &str| {
        json!({ "mcp-app:item-1": { "kind": "untrusted", "value": view }, "orquester": { "kind": "application", "value": "Orquester tools block" } })
    };
    assert_eq!(contexts, [context("initial app view"), context(update)]);
    cleanups.run().await;
}
