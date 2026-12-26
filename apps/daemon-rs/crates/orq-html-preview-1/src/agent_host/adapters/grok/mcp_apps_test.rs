//! Port of apps/daemon/src/agent-host/adapters/grok/mcp-apps.test.ts
//!
//! Grok adapter: MCP Apps (spec 2026-10-14 §3): the readers of what Grok 1.0.46 says about a UI resource (frames from the 2026-10-14 probe, spec
//! appendix), and the REAL adapter against the scripted mock peer: a completed `use_tool` call's resource captured through
//! `_x.ai/mcp/read_resource` onto its row ahead of the reply and the turn's end, a stop that lets a hanging capture go, and an app's own requests.
//!
//! Nothing sleeps: every wait is on an emitted event or a logged frame.
use super::create_grok_adapter;
use orq_adapter_grok_3::agent_host::adapters::grok::mcp_apps::{
    grok_call_tool_result, grok_mcp_app_call_of, grok_mcp_tools, grok_resource_contents, with_grok_mcp_app,
};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterLogger, AgentAdapter, Clock, IdGen, LogDetail, McpAppCallToolInput, McpAppReadResourceInput, SendTurnInput,
    StartSessionInput, StopSessionOptions,
};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, InteractionMode, ModelSelection, RuntimeEvent, RuntimeMode, mcp_app_reference_of_activity_payload,
};
use rt::abort::AbortController;
use rt::date::Date;
use rt::events::Emitter;
use rt::fs::RmOptions;
use rt::testing::fixture_path;
use rt::{Deferred, Env, json};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const STORED_ID: &str = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
const SESSION_ID: &str = "01a0c19e-de22-78c0-a72a-7e230ccfbec0";

/// The completed `use_tool` update the probe captured (session id shortened), with `overrides`; one of `Null` takes its field out.
fn completed_update(overrides: Value) -> Value {
    let mut update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-a0c1eb77-1",
        "status": "completed",
        "rawOutput": { "type": "MCP", "tool_name": "show_widget", "server_name": "apps", "output": { "OkayOutput": "widget shown\n{\"n\":1}" } },
        "_meta": { "ui": { "resourceUri": "ui://stub/widget.html", "visibility": ["model", "app"] }, "ui/resourceUri": "ui://stub/widget.html" },
    });
    let fields = update.as_object_mut().unwrap();
    json::spread(fields, &overrides);
    fields.retain(|_, value| !value.is_null());
    json!({ "sessionId": "s1", "update": update })
}

/// a completed MCP call naming a ui:// resource is one to capture
#[test]
fn a_completed_mcp_call_with_a_ui_resource_is_captured() {
    let call = grok_mcp_app_call_of(&completed_update(json!({}))).unwrap();
    assert_eq!(
        [call.tool_call_id, call.server, call.tool, call.resource_uri],
        ["call-a0c1eb77-1", "apps", "show_widget", "ui://stub/widget.html"].map(str::to_owned)
    );
    let none = |overrides: Value| assert!(grok_mcp_app_call_of(&completed_update(overrides.clone())).is_none(), "{overrides}");
    none(json!({ "status": "failed" }));
    none(json!({ "_meta": null }));
    none(json!({ "rawOutput": { "type": "Bash", "output": "x" } }));
    none(json!({ "sessionUpdate": "tool_call" }));
    none(json!({ "_meta": { "ui": { "resourceUri": "https://evil.example.com" } } }));
}

/// the extension answers are read wrapped or not
#[test]
fn the_extension_answers_are_read_wrapped_or_not() {
    let contents = json!([{ "uri": "ui://stub/widget.html", "mimeType": "text/html;profile=mcp-app", "text": "<p>" }]);
    assert_eq!(Value::Array(grok_resource_contents(&json!({ "result": { "contents": contents } }))), contents);
    assert_eq!(Value::Array(grok_resource_contents(&json!({ "contents": contents }))), contents);
    assert!(grok_resource_contents(&json!({ "result": {} })).is_empty());
    let answer = json!({ "content": [{ "type": "text", "text": "widget shown" }] });
    assert_eq!(json::to_value(&grok_call_tool_result(&json!({ "result": answer }))), answer);
    let definition =
        json!({ "name": "show_widget", "description": "Shows a widget", "_meta": { "ui": { "visibility": ["model", "app"] } }, "enabled": true });
    let listed = json!({
        "result": { "servers": [{
            "name": "apps",
            "session": { "status": "ready", "tools": [definition, { "name": "off", "enabled": false }] },
        }] },
    });
    let tools = grok_mcp_tools(&listed, "apps");
    assert_eq!(tools.len(), 1);
    assert_eq!((tools[0].name.as_str(), tools[0].title.as_deref(), tools[0].read_only), ("show_widget", None, false));
    assert_eq!(tools[0].meta, Some(json!({ "ui": { "visibility": ["model", "app"] } })));
    assert_eq!(tools[0].definition, definition);
    assert!(grok_mcp_tools(&listed, "other").is_empty());
}

/// only the call's own completion takes the app
#[test]
fn only_the_calls_own_completion_takes_the_app() {
    let mcp_app = json!({ "attachmentId": STORED_ID, "server": "apps", "tool": "show_widget", "resourceUri": "ui://stub/widget.html" });
    let patch = with_grok_mcp_app("call-1", Deserialize::deserialize(&mcp_app).unwrap());
    let completion = |item_id: &str| -> RuntimeEvent {
        let event = json!({
            "eventId": "e1", "provider": "grok", "threadId": "t1", "createdAt": "2026-10-14T00:00:00.000Z",
            "type": "item.completed", "itemId": item_id,
            "payload": { "itemType": "dynamic_tool_call", "data": { "a": 1 } },
        });
        Deserialize::deserialize(&event).unwrap()
    };
    assert_eq!(json::to_value(&patch(completion("call-1")))["payload"]["data"], json!({ "a": 1, "mcpApp": mcp_app }));
    let other = completion("call-2");
    assert_eq!(patch(other.clone()), other);
}

// The real adapter against the mock peer

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}
struct Epoch;
impl Clock for Epoch {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        "2026-10-14T00:00:00.000Z".to_owned()
    }
}
#[derive(Default)]
struct CountedIds(Cell<i64>);
impl CountedIds {
    fn next(&self) -> i64 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountedIds {
    fn event_id(&self) -> String {
        format!("e{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("u{}", self.next())
    }
}

/// What the rig recorded: grows at the end only, and tells of it.
struct Recorded {
    rows: RefCell<Vec<Value>>,
    grew: Emitter<()>,
}
impl Default for Recorded {
    fn default() -> Self {
        Self { rows: RefCell::default(), grew: Emitter::new() }
    }
}
impl Recorded {
    fn push(&self, row: Value) {
        self.rows.borrow_mut().push(row);
        self.grew.emit(&());
    }
    fn len(&self) -> usize {
        self.rows.borrow().len()
    }
    fn position(&self, predicate: impl Fn(&Value) -> bool) -> Option<usize> {
        self.rows.borrow().iter().position(predicate)
    }
    fn count(&self, predicate: impl Fn(&Value) -> bool) -> usize {
        self.rows.borrow().iter().filter(|row| predicate(row)).count()
    }
    fn get(&self, index: usize) -> Value {
        self.rows.borrow()[index].clone()
    }
    /// The first row from `after` on that `predicate` takes, waiting for it.
    async fn wait(&self, after: usize, predicate: impl Fn(&Value) -> bool) -> Value {
        loop {
            let found = self.rows.borrow().iter().skip(after).find(|row| predicate(row)).cloned();
            if let Some(found) = found {
                return found;
            }
            let grew = Deferred::new();
            let told = grew.clone();
            let listener = self.grew.on(move |()| {
                told.resolve(());
            });
            grew.promise().await;
            listener.off();
        }
    }
}

struct Rig {
    adapter: Rc<dyn AgentAdapter>,
    events: Rc<Recorded>,
    /// The frames sent to the CLI.
    sent: Rc<Recorded>,
    /// The bytes of each stored attachment.
    stored: Rc<RefCell<Vec<String>>>,
    controller: AbortController,
    cwd: String,
}

async fn rig(scenario: &str, env: &[(&str, &str)]) -> Rig {
    let cwd = rt::fs::mkdtemp(&rt::path::join(&[&rt::os::tmpdir(), "grok-mcp-apps-"])).await.unwrap();
    let (events, sent, stored) = (Rc::<Recorded>::default(), Rc::<Recorded>::default(), Rc::<RefCell<Vec<String>>>::default());
    let controller = AbortController::new();
    let path = rt::env::get("PATH").unwrap_or_default();
    let mut child_env: Env =
        [("PATH", path.as_str()), ("HOME", &cwd), ("TMPDIR", &cwd), ("GROK_MOCK_SCENARIO", scenario)].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
    child_env.extend(env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    let here = |dir: &str| dir.to_owned();
    let (attachment, attachments, tmp) = (here(&cwd), here(&cwd), here(&cwd));
    let (stores, sends) = (stored.clone(), sent.clone());
    let adapter = create_grok_adapter(AdapterContext {
        logger: Rc::new(Quiet),
        clock: Rc::new(Epoch),
        ids: Rc::new(CountedIds::default()),
        resolve_attachment_path: Rc::new(move |_, _| {
            let path = attachment.clone();
            Box::pin(async move { Ok(path) })
        }),
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: Some(Rc::new(move |_, input| {
            stores.borrow_mut().push(input.bytes);
            Box::pin(async { Ok(STORED_ID.to_owned()) })
        })),
        log_raw_frame: Rc::new(move |_, entry| {
            if entry["direction"] == "send" {
                sends.push(entry["frame"].clone());
            }
        }),
        build_env: Rc::new(move |_| Ok(child_env.clone())),
        resolve_bin: Rc::new(|_| Box::pin(async { Ok(Some(fixture_path("agent-host/adapters/grok/testing/mock-grok.mjs"))) })),
        session_path: Rc::new(move || path.clone()),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal: controller.signal(),
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    })
    .await
    .unwrap();
    let (stream, recorded) = (adapter.events(), events.clone());
    rt::spawn(async move {
        while let Some(event) = stream.next().await.unwrap() {
            recorded.push(json::to_value(&event));
        }
    })
    .detach();
    let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: cwd.clone() };
    let model = ModelSelection { model: "grok-4.6".to_owned(), ..ModelSelection::default() };
    adapter.start_session(StartSessionInput::new("t1", &cwd, home, model, RuntimeMode::ApprovalRequired)).await.unwrap();
    Rig { adapter, events, sent, stored, controller, cwd }
}

impl Rig {
    fn send(&self, text: &str) -> rt::Promise<rt::Result<orq_agent_host_boxes_1::agent_host::adapter::SendTurnResult>> {
        self.adapter.send_turn(SendTurnInput {
            thread_id: "t1".to_owned(),
            input: text.to_owned(),
            attachments: Vec::new(),
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        })
    }
    async fn dispose(self) {
        self.controller.abort();
        self.adapter.stop_all().await.unwrap();
        rt::fs::rm(&self.cwd, RmOptions::RECURSIVE_FORCE).await.unwrap();
    }
    fn turns_completed(&self) -> usize {
        self.events.count(is("turn.completed"))
    }
}

fn is(event_type: &'static str) -> impl Fn(&Value) -> bool {
    move |event| event["type"] == event_type
}
fn is_completion_of(item_id: &'static str) -> impl Fn(&Value) -> bool {
    move |event| event["type"] == "item.completed" && event["itemId"] == item_id
}
fn is_app_completion(event: &Value) -> bool {
    is_completion_of("call-app-1")(event)
}
fn method(name: &'static str) -> impl Fn(&Value) -> bool {
    move |frame| frame["method"] == name
}
const READ_RESOURCE: &str = "_x.ai/mcp/read_resource";

/// a completed use_tool call's app is captured onto its row, ahead of the reply and the turn's end
#[rt::test]
async fn an_app_is_captured_onto_its_calls_row() {
    let r = rig("mcp-app", &[]).await;
    r.send("show it").await.unwrap();
    r.events.wait(0, is("turn.completed")).await;
    let read = r.sent.position(method(READ_RESOURCE)).map(|index| r.sent.get(index)).unwrap_or_default();
    assert_eq!(read["params"], json!({ "sessionId": SESSION_ID, "server": "apps", "uri": "ui://apps/widget.html" }));
    assert_eq!(r.stored.borrow().len(), 1);
    assert!(r.stored.borrow()[0].starts_with(r#"<!doctype html><meta http-equiv="Content-Security-Policy""#));
    let index = r.events.position(is_app_completion).unwrap();
    assert_eq!(
        r.events.get(index)["payload"]["data"]["mcpApp"],
        json!({ "attachmentId": STORED_ID, "server": "apps", "tool": "show_widget", "resourceUri": "ui://apps/widget.html", "prefersBorder": true })
    );
    // The mock's reply streams `echo:show it` after the call.
    let reply = r.events.position(|event| event["type"] == "content.delta" && event["payload"]["delta"] == "echo:show it");
    let reply = reply.expect("the reply was emitted");
    assert!(index < reply, "before the reply");
    assert!(index < r.events.position(is("turn.completed")).unwrap(), "before the turn's end");
    r.dispose().await;
}

/// a read slower than the 4 s probe deadline is still captured, and a second turn reuses it without reading
#[rt::test]
async fn a_slow_read_is_captured_and_reused() {
    // The second turn calls ANOTHER tool of the server that shares the resource.
    let r = rig("mcp-app-slow", &[("GROK_MOCK_SECOND_TOOL", "edit_widget")]).await;
    // The read's deadline runs on the jumped clock: 4.5 s pass at once, and the mock answers the read only when the next `_x.ai/mcp/list` arrives.
    r.send("show it").await.unwrap();
    r.sent.wait(0, method(READ_RESOURCE)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(AGENT_HOST_DEADLINES.probe_ms as u64 + 500)).await;
    tokio::time::resume();
    let listed = r.adapter.mcp_apps().unwrap().list_tools("t1", "apps");
    r.events.wait(0, is("turn.completed")).await;
    listed.await.unwrap();
    let first = r.events.get(r.events.position(is_app_completion).unwrap());
    assert_eq!(first["payload"]["data"]["mcpApp"]["attachmentId"], STORED_ID);
    let before_again = r.sent.len();
    r.send("again").await.unwrap();
    {
        let settled = async {
            while r.turns_completed() < 2 {
                r.events.wait(r.events.len(), is("turn.completed")).await;
            }
        };
        let read_again = r.sent.wait(before_again, method(READ_RESOURCE));
        tokio::select! { () = settled => {}, _ = read_again => {} }
    }
    assert_eq!(r.sent.count(method(READ_RESOURCE)), 1, "read once");
    while r.turns_completed() < 2 {
        r.events.wait(r.events.len(), is("turn.completed")).await;
    }
    assert_eq!(r.stored.borrow().len(), 1, "stored once");
    let second = r.events.position(is_completion_of("call-app-2")).expect("the second turn's call completed");
    let calls = |event: &Value| event["type"] == "item.completed" && event["itemId"].as_str().is_some_and(|id| id.starts_with("call-app-"));
    assert_eq!(r.events.count(calls), 2);
    let data = r.events.get(second)["payload"]["data"].clone();
    // The reused snapshot, as the second call's own reference: the row's own-call check accepts it.
    assert_eq!(
        data["mcpApp"],
        json!({ "attachmentId": STORED_ID, "server": "apps", "tool": "edit_widget", "resourceUri": "ui://apps/widget.html", "prefersBorder": true })
    );
    let reference = mcp_app_reference_of_activity_payload(&json!({ "itemType": "dynamic_tool_call", "data": data }));
    assert_eq!(json::to_value(&reference), data["mcpApp"]);
    r.dispose().await;
}

/// a stop lets a hanging capture go: the call completes plain, in order, before the turn's end
#[rt::test]
async fn a_stop_lets_a_hanging_capture_go() {
    let r = rig("mcp-app-hang", &[]).await;
    r.send("show it").detach();
    r.sent.wait(0, method(READ_RESOURCE)).await;
    assert_eq!(r.events.position(is_app_completion), None, "the completion waits for its capture");
    r.adapter.stop_session("t1", StopSessionOptions::default()).await.unwrap();
    r.events.wait(0, is("session.exited")).await;
    let index = r.events.position(is_app_completion).unwrap();
    assert!(r.events.get(index)["payload"]["data"].get("mcpApp").is_none());
    assert!(index < r.events.position(is("turn.completed")).unwrap());
    assert!(r.stored.borrow().is_empty());
    r.dispose().await;
}

/// an app's requests go through the CLI's own MCP client; no model context is offered
#[rt::test]
async fn an_apps_requests_go_through_the_clis_own_client() {
    let r = rig("happy", &[]).await;
    let apps = r.adapter.mcp_apps().unwrap();
    assert!(!apps.model_context());
    let tools = apps.list_tools("t1", "apps").await.unwrap();
    assert_eq!(tools.iter().map(|tool| (tool.name.as_str(), tool.read_only)).collect::<Vec<_>>(), [("show_widget", false)]);
    let arguments = Map::from_iter([("n".to_owned(), json!(2))]);
    let called = apps.call_tool("t1", McpAppCallToolInput { server: "apps".to_owned(), tool: "show_widget".to_owned(), arguments }).await.unwrap();
    assert_eq!(json::to_value(&called), json!({ "content": [{ "type": "text", "text": "called show_widget" }] }));
    let call = r.sent.get(r.sent.position(method("_x.ai/mcp/call")).unwrap());
    assert_eq!(call["params"], json!({ "sessionId": SESSION_ID, "server": "apps", "tool": "show_widget", "arguments": { "n": 2 } }));
    let read = apps.read_resource("t1", McpAppReadResourceInput { server: "apps".to_owned(), uri: "ui://apps/x".to_owned() }).await.unwrap();
    assert_eq!(read.contents.len(), 1);
    // One listing serves `tool-info` and `call-tool`; the CLI's `tools_changed` (sent by the mock on `_x.ai/mcp/call`) drops it, with no warning.
    apps.list_tools("t1", "apps").await.unwrap();
    let lists = || r.sent.count(method("_x.ai/mcp/list"));
    assert_eq!(lists(), 2, "listed again after the call's tools_changed");
    apps.list_tools("t1", "apps").await.unwrap();
    assert_eq!(lists(), 2, "then cached");
    rt::promise::tick().await;
    rt::promise::tick().await;
    let warned = r.events.count(|event| event["type"] == "runtime.warning" && json::stringify(&event["payload"]).contains("tools_changed"));
    assert_eq!(warned, 0);
    let refused = apps.list_tools("nope", "apps").await.unwrap_err();
    assert!(refused.message().contains("session is not running"), "{refused:?}");
    r.dispose().await;
}
