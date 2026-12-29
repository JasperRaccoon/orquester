//! Tests of this port beside the ported ones: what the adapter makes of the odd frames, parked requests and failures `index.test.ts` does not
//! send. Every expected row and wire line is what the TypeScript adapter gave for the same frames.
use super::index_test::{Setup, model, setup_with, turn};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AgentAdapter, ApprovalResponseOptions, IdGen, RefreshSnapshotInput, SendTurnInput, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, AttachmentRef, ModelSelection, ProviderOptionSelection, RuntimeMode};
use rt::json;
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// Answers a prompt with the frames its text lists: `"$id"` is the prompt's id, `"$first"` the oldest open one's. Keeps what it was sent.
const SCRIPTED_CLI: &str = r##"#!/usr/bin/env node
const { appendFileSync, readFileSync } = require("node:fs");
const setup = JSON.parse(readFileSync(__dirname + "/setup.json", "utf8"));
const send = frame => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...frame }) + "\n");
const prompts = [];
require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
  const { jsonrpc, ...frame } = JSON.parse(line);
  appendFileSync(__dirname + "/log", JSON.stringify(frame) + "\n");
  const { id, method, params } = frame;
  if (method === "initialize") return send({ id, result: setup.initialize });
  if (method === "session/new" || method === "session/resume") return send({ id, result: setup.open });
  if (method === "session/set_config_option" || method === "session/close") return send({ id, result: {} });
  if (method === "session/cancel") return prompts.splice(0).forEach(id => send({ id, result: { stopReason: "cancelled" } }));
  if (method !== "session/prompt") return;
  prompts.push(id);
  let frames = [];
  try { frames = JSON.parse(params.prompt[0].text.split("\n")[0]); } catch {}
  for (const frame of frames) {
    if (frame === "exit") process.exit(0);
    if (frame.id === "$id") { frame.id = id; prompts.pop(); }
    if (frame.id === "$first") frame.id = prompts.shift();
    send(frame);
  }
});"##;

/// `u1`, `u2`, …, a message's with its prefix.
#[derive(Default)]
struct CountingIds(Cell<u32>);
impl CountingIds {
    fn count(&self) -> u32 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountingIds {
    fn event_id(&self) -> String {
        "e".to_owned()
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.count())
    }
    fn uuid(&self) -> String {
        format!("u{}", self.count())
    }
}

fn initialize() -> Value {
    json!({
        "protocolVersion": 1, "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.30" },
        "agentCapabilities": {
            "sessionCapabilities": { "resume": {}, "close": {} }, "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
        },
    })
}

/// The adapter over the scripted CLI, which answers `initialize` and the session's opening as given.
async fn scripted(initialize: Value, open: Value) -> Setup {
    let s = setup_with(SCRIPTED_CLI, Rc::new(CountingIds::default())).await;
    s.cwd.write("setup.json", &json!({ "initialize": initialize, "open": open }).to_string());
    s
}

fn update(update: Value) -> Value {
    json!({ "method": "session/update", "params": { "sessionId": "s", "update": update } })
}
fn permission(id: i64, params: Value) -> Value {
    let mut params = params;
    params.as_object_mut().unwrap().entry("sessionId").or_insert("s".into());
    json!({ "id": id, "method": "session/request_permission", "params": params })
}

impl Setup {
    async fn open(&self) {
        self.start_session(StartSessionInput { runtime_mode: RuntimeMode::ApprovalRequired, model_selection: model("default"), ..self.start() }).await.unwrap();
        self.rows("thread.started").await;
    }
    async fn script(&self, frames: Value) {
        self.send_turn(turn(&frames.to_string())).await.unwrap();
    }
    /// The events up to the first `last`, or to the stream's end, without the fields every event has.
    async fn rows(&self, last: &str) -> Vec<Value> {
        let mut rows = Vec::new();
        while let Some(event) = self.events().next().await.unwrap() {
            let mut row = json::to_value(&event);
            for key in ["eventId", "threadId", "createdAt"] {
                json::delete(row.as_object_mut().unwrap(), key);
            }
            let ends = row["type"] == last;
            rows.push(row);
            if ends {
                break;
            }
        }
        rows
    }
    /// The one event a prompt answered by `frame` ends with.
    async fn outcome(&self, frame: Value) -> Value {
        self.script(json!([frame])).await;
        self.rows("turn.completed").await.pop().unwrap()["payload"].clone()
    }
    /// What the CLI was sent after `initialize`.
    fn sent(&self) -> Vec<Value> {
        let log = rt::fs::sync::read_file_to_string(&self.cwd.join("log")).unwrap();
        log.lines().skip(1).map(|line| json::parse(line).unwrap()).collect()
    }
    async fn approve(&self, request_id: &str, decision: ApprovalDecision) -> rt::Result<()> {
        self.respond_to_approval("t", request_id, decision, ApprovalResponseOptions::default()).await
    }
    async fn answer(&self, request_id: &str, answers: Value) -> rt::Result<()> {
        self.respond_to_user_input("t", request_id, answers.as_object().unwrap().clone(), UserInputResponseOptions::default()).await
    }
}

fn without_turn(rows: Vec<Value>) -> Vec<Value> {
    let strip = |mut row: Value| {
        json::delete(row.as_object_mut().unwrap(), "turnId");
        row
    };
    rows.into_iter().map(strip).collect()
}
fn warning(message: &str) -> Value {
    json!({ "type": "runtime.warning", "payload": { "message": message } })
}
fn threw() -> Value {
    warning("acp: notification handler for session/update threw")
}

/// "an odd update costs a warning or its own row, never the turn or the updates after it"
#[rt::test]
async fn odd_updates() {
    let s = scripted(initialize(), json!({ "sessionId": "s" })).await;
    s.open().await;
    let command = |body: Value| update(json!({ "sessionUpdate": "available_commands_update", "availableCommands": body }));
    s.script(json!([
        update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "a" } })),
        update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "image" } })),
        update(json!({ "sessionUpdate": "agent_message_chunk" })),
        update(json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "b" } })),
        update(json!({ "sessionUpdate": "tool_call" })),
        update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "1", "kind": "edit", "title": "T", "rawInput": { "a": 1, "token": "x" }, "rawOutput": "o",
            "content": [{ "type": "content" }], "locations": [{ "path": "p" }],
        })),
        update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "1", "title": null, "rawOutput": null, "content": null, "rawInput": null })),
        update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "1", "status": "failed", "kind": null })),
        update(json!({ "sessionUpdate": "tool_call", "toolCallId": "2", "title": "Run mcp_orquester_list_x?", "kind": "read" })),
        update(json!({ "sessionUpdate": "tool_call", "toolCallId": 7, "title": "" })),
        update(json!({ "sessionUpdate": "tool_call", "toolCallId": "7", "title": "" })),
        update(json!({ "sessionUpdate": "plan", "entries": [{ "content": "x", "status": "in_progress" }, { "content": "y", "status": "completed" }, null, { "content": 5 }] })),
        update(json!({ "sessionUpdate": "plan" })),
        update(json!({ "sessionUpdate": "session_info_update", "title": " " })),
        update(json!({ "sessionUpdate": "session_info_update", "title": "N" })),
        update(json!({ "sessionUpdate": "usage_update", "used": 0, "size": 0 })),
        update(json!({ "sessionUpdate": "usage_update", "used": 1.5, "size": 9 })),
        update(json!({ "sessionUpdate": "usage_update", "used": 0, "size": 9 })),
        update(json!({ "sessionUpdate": "user_message_chunk" })),
        update(json!({ "sessionUpdate": "x".repeat(120) })),
        update(json!({})),
        update(Value::Null),
        { "method": "session/update", "params": { "sessionId": "other", "update": { "sessionUpdate": "plan" } } },
        update(json!({ "sessionUpdate": "available_commands_update" })),
        command(json!([{ "name": "/a", "description": "d", "input": { "hint": "h" } }, { "name": " " }, { "description": "n" }, { "name": "//b", "description": "e", "input": {} }])),
        { "id": "$id", "result": { "stopReason": "max_tokens" } },
    ]))
    .await;
    let item = |stage: &str, id: &str, payload: Value| json!({ "type": format!("item.{stage}"), "itemId": id, "payload": payload });
    let ours = |status: &str| json!({ "itemType": "mcp_tool_call", "title": "Run mcp_orquester_list_x?", "data": { "server": "orquester", "tool": "list_x" }, "status": status });
    let edit = |kind: &str, title: &str, raw_input: Value, status: &str| {
        let data = json!({ "rawInput": raw_input, "rawOutput": "o", "content": [{ "type": "content" }], "locations": [{ "path": "p" }] });
        json!({ "itemType": kind, "title": title, "data": data, "status": status })
    };
    let rows = s.rows("turn.completed").await;
    assert!(rows.iter().all(|row| row["turnId"] == "agy-turn-u1"), "{rows:?}");
    let expected = [
        json!({ "type": "turn.started", "payload": { "model": "default" } }),
        item("started", "agy-2", json!({ "itemType": "assistant_message", "status": "inProgress" })),
        json!({ "type": "content.delta", "itemId": "agy-2", "payload": { "streamKind": "assistant_text", "delta": "a" } }),
        warning("Unsupported Antigravity message content."),
        warning("Unsupported Antigravity message content."),
        item("completed", "agy-2", json!({ "itemType": "assistant_message", "status": "completed" })),
        json!({ "type": "content.delta", "payload": { "streamKind": "reasoning_text", "delta": "b" } }),
        warning("Antigravity sent a tool call without an id."),
        item("started", "1", edit("file_change", "T", json!({ "a": 1, "token": "<redacted>" }), "inProgress")),
        item("updated", "1", edit("file_change", "T", Value::Null, "inProgress")),
        item("completed", "1", edit("file_change", "T", Value::Null, "failed")),
        item("started", "2", ours("inProgress")),
        warning("Antigravity sent a tool call without an id."),
        item("started", "7", json!({ "itemType": "dynamic_tool_call", "title": "", "data": {}, "status": "inProgress" })),
        json!({ "type": "turn.plan.updated", "payload": { "plan": [{ "step": "x", "status": "inProgress" }, { "step": "y", "status": "completed" }, { "step": "", "status": "pending" }] } }),
        threw(),
        json!({ "type": "thread.metadata.updated", "payload": { "name": "N" } }),
        json!({ "type": "thread.token-usage.updated", "payload": { "usage": { "usedTokens": 0, "maxTokens": 9 } } }),
        warning(&format!("Unrecognized Antigravity update: {}", "x".repeat(100))),
        warning("Unrecognized Antigravity update: undefined"),
        warning("Invalid Antigravity session update."),
        warning("Invalid Antigravity session update."),
        threw(),
        item("completed", "2", ours("failed")),
        item("completed", "7", json!({ "itemType": "dynamic_tool_call", "title": "", "data": {}, "status": "failed" })),
        json!({ "type": "turn.completed", "payload": { "state": "failed", "stopReason": "max_tokens", "errorMessage": "Antigravity stopped (max_tokens)." } }),
    ];
    for (row, expected) in without_turn(rows.clone()).iter().zip(&expected) {
        assert_eq!(row, expected);
    }
    assert_eq!(rows.len(), expected.len());
    let catalog = s.session_catalog("t").await.unwrap().unwrap();
    let commands = json!([{ "name": "a", "description": "d", "input": { "hint": "h" } }, { "name": "/b", "description": "e" }]);
    assert_eq!(json::to_value(&catalog.slash_commands), commands);
    s.done().await;
}

/// "a warning about an unknown event never carries the secrets the event holds"
#[rt::test]
async fn a_warning_never_carries_the_events_secrets() {
    let s = scripted(initialize(), json!({ "sessionId": "s" })).await;
    s.open().await;
    s.script(json!([
        update(json!({ "sessionUpdate": "Bearer orq-secret-1", "token": "orq-secret-2" })),
        { "id": "$id", "result": { "stopReason": "end_turn" } },
    ]))
    .await;
    let rows = without_turn(s.rows("turn.completed").await);
    assert_eq!(rows[1], warning("Unrecognized Antigravity update: Bearer [redacted]"));
    s.done().await;
}

/// a prompt's failure is told without the RPC's text; the first failure of a steered turn is its outcome, once every prompt ended
#[rt::test]
async fn failed_prompts_and_a_lost_cli() {
    let s = scripted(initialize(), json!({ "sessionId": "s" })).await;
    s.open().await;
    let failed = |reason: &str, message: &str| json!({ "state": "failed", "stopReason": reason, "errorMessage": message });
    let quota = failed("error", "Antigravity's usage limit was reached. Check the plan and quota in the official CLI.");
    let rejected = failed("error", "Antigravity rejected session/prompt (ACP -7).");
    let error = |code: i64, message: &str| json!({ "id": "$id", "error": { "code": code, "message": message } });
    assert_eq!(s.outcome(json!({ "id": "$id", "result": null })).await, json!({ "state": "failed", "errorMessage": "Antigravity stopped (undefined)." }));
    let null = json!({ "state": "failed", "stopReason": null, "errorMessage": "Antigravity stopped (null)." });
    assert_eq!(s.outcome(json!({ "id": "$id", "result": { "stopReason": null } })).await, null);
    assert_eq!(s.outcome(error(-32003, "private")).await, quota);
    assert_eq!(s.outcome(error(-1, "my Rate-Limit")).await, quota);
    assert_eq!(s.outcome(error(-7, "private")).await, rejected);

    s.script(json!([])).await;
    s.script(json!([error(-7, "private")])).await;
    s.script(json!([{ "id": "$id", "result": { "stopReason": "end_turn" } }, { "id": "$first", "result": { "stopReason": "refusal" } }])).await;
    let steered = without_turn(s.rows("turn.completed").await);
    assert_eq!(steered, [json!({ "type": "turn.started", "payload": { "model": "default" } }), json!({ "type": "turn.completed", "payload": rejected })]);

    s.script(json!(["exit"])).await;
    let rows = without_turn(s.rows("session.exited").await);
    let lost = [
        json!({ "type": "turn.completed", "payload": { "state": "failed", "errorMessage": "Antigravity exited during the turn." } }),
        json!({ "type": "session.exited", "payload": { "recoverable": true, "exitKind": "error", "reason": "The Antigravity CLI exited." } }),
    ];
    assert_eq!(rows[1..], lost);
    assert!(!s.has_session("t"));
    assert_eq!(s.send_turn(turn("x")).await.unwrap_err().message(), "Antigravity session is not running.");
    s.done().await;
}

/// a request is shown by what it acts on, refused when it is ambiguous, answered once; a cancel or a stop answers the parked ones first
#[rt::test]
async fn permission_requests() {
    let s = scripted(initialize(), json!({ "sessionId": "s" })).await;
    s.open().await;
    let (allow, deny) = (json!({ "kind": "allow_once", "optionId": "1", "name": "" }), json!({ "kind": "reject_once", "optionId": "2", "name": "No" }));
    let both = json!([allow, deny]);
    let end = update(json!({ "sessionUpdate": "session_info_update", "title": "end" }));
    s.script(json!([
        update(json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "kind": "execute", "title": "Tracked", "rawInput": { "Path": " ", "File": "/f" } })),
        permission(100, json!({ "toolCall": { "toolCallId": "c" }, "options": both })),
        permission(101, json!({
            "subject": { "type": "command", "command": "ls" }, "options": both,
            "toolCall": { "toolCallId": "d", "kind": "edit", "rawInput": null, "content": null },
        })),
        permission(102, json!({ "toolCall": { "toolCallId": "interaction_1", "title": "" }, "options": both })),
        permission(103, json!({ "sessionId": "other", "toolCall": { "toolCallId": "d" }, "options": both })),
        permission(104, json!({ "toolCall": { "toolCallId": "d" }, "options": [allow, allow] })),
        permission(105, json!({ "toolCall": { "toolCallId": "d" }, "options": [{ "kind": "allow_once", "optionId": " ", "name": "" }] })),
        permission(106, json!({ "toolCall": { "toolCallId": "interaction_2" }, "options": [allow, { "kind": "allow_always", "optionId": "3", "name": "x" }] })),
        permission(107, json!({ "toolCall": { "toolCallId": "d" }, "options": [] })),
        end,
    ]))
    .await;
    let choices = json!([{ "decision": "accept", "label": "Allow once" }, { "decision": "decline", "label": "No" }, { "decision": "cancel", "label": "Cancel" }]);
    let (invalid, ambiguous) = ("Rejected an invalid or out-of-session Antigravity request.", "Rejected ambiguous Antigravity permission options.");
    let asked = without_turn(s.rows("thread.metadata.updated").await);
    let expected = [
        json!({ "type": "request.opened", "requestId": "u2", "itemId": "c", "payload": {
            "requestType": "exec_command_approval", "dismissible": false, "detail": "/f", "options": choices, "args": { "Path": " ", "File": "/f" },
        } }),
        json!({ "type": "request.opened", "requestId": "u3", "itemId": "d", "payload": {
            "requestType": "file_change_approval", "dismissible": false, "detail": "ls", "options": choices, "args": null,
        } }),
        json!({ "type": "user-input.requested", "requestId": "u4", "payload": { "dismissible": false, "isBlocking": true, "questions": [{
            "id": "interaction_1", "header": "Question", "question": "Antigravity", "allowCustomAnswer": false,
            "options": [{ "value": "1", "label": "1", "description": "" }, { "value": "2", "label": "No", "description": "" }],
        }] } }),
        warning(invalid),
        warning(ambiguous),
        warning(ambiguous),
        warning(ambiguous),
        warning(invalid),
    ];
    assert_eq!(asked[2..asked.len() - 1], expected);

    assert_eq!(s.answer("u2", json!({})).await.unwrap_err().message(), "No matching Antigravity request.");
    assert!(s.approve("u4", ApprovalDecision::Accept).await.is_err());
    s.approve("u2", ApprovalDecision::AcceptForSession).await.unwrap();
    assert!(s.approve("u2", ApprovalDecision::Accept).await.is_err(), "answered already");
    s.answer("u4", json!({ "interaction_1": ["1", "2"] })).await.unwrap();
    s.script(json!([permission(108, json!({ "toolCall": { "toolCallId": "d" }, "options": [allow] })), end])).await;
    let answered = without_turn(s.rows("thread.metadata.updated").await);
    let expected = [
        json!({ "type": "request.resolved", "requestId": "u2", "payload": { "requestType": "exec_command_approval", "decision": "cancel" } }),
        json!({ "type": "user-input.resolved", "requestId": "u4", "payload": { "answers": { "interaction_1": ["1", "2"] } } }),
        json!({ "type": "request.opened", "requestId": "u8", "itemId": "d", "payload": {
            "requestType": "dynamic_tool_call", "dismissible": false, "detail": "Antigravity",
            "options": [{ "decision": "accept", "label": "Allow once" }, { "decision": "cancel", "label": "Cancel" }],
        } }),
    ];
    assert_eq!(answered[..answered.len() - 1], expected);

    s.approve("u3", ApprovalDecision::Decline).await.unwrap();
    s.interrupt_turn("t", Some("another")).await.unwrap();
    s.interrupt_turn("t", None).await.unwrap();
    let cancelled = without_turn(s.rows("turn.completed").await);
    let tracked = json!({ "itemType": "command_execution", "title": "Tracked", "data": { "rawInput": { "Path": " ", "File": "/f" } }, "status": "failed" });
    let interrupted = json!({ "type": "turn.completed", "payload": { "state": "interrupted", "stopReason": "cancelled" } });
    let withdrawn = |id: &str| json!({ "type": "request.resolved", "requestId": id, "payload": { "requestType": "dynamic_tool_call", "decision": "cancel", "withdrawn": true } });
    let expected = [
        json!({ "type": "request.resolved", "requestId": "u3", "payload": { "requestType": "file_change_approval", "decision": "decline" } }),
        withdrawn("u8"),
        json!({ "type": "item.completed", "itemId": "c", "payload": tracked }),
        interrupted.clone(),
    ];
    assert_eq!(cancelled, expected);

    s.script(json!([permission(200, json!({ "toolCall": { "toolCallId": "d" }, "options": both }))])).await;
    s.rows("request.opened").await;
    s.stop_all().await.unwrap();
    assert_eq!(without_turn(s.rows("").await), [withdrawn("u10"), interrupted]);

    // The answers in the order given, each before the cancel it came with; the conversation is closed last.
    let calls: Vec<Value> = s.sent().iter().map(|frame| frame.get("method").unwrap_or(&frame["id"]).clone()).collect();
    let expected = json!([
        "session/new", "session/set_config_option", "session/prompt", 103, 104, 105, 106, 107, 100, 102, "session/prompt", 101, 108, "session/cancel",
        "session/set_config_option", "session/prompt", 200, "session/cancel", "session/close",
    ]);
    assert_eq!(Value::from(calls), expected);
    let outcome = |id: i64| s.sent().iter().find(|frame| frame["id"] == id && frame.get("result").is_some()).unwrap()["result"].clone();
    assert_eq!(outcome(101), json!({ "outcome": { "outcome": "selected", "optionId": "2" } }));
    assert_eq!(outcome(100), json!({ "outcome": { "outcome": "cancelled" } }));
    s.done().await;
}

/// a turn's selection goes to the CLI's own option ids, and only what the CLI takes inline is sent inline
#[rt::test]
async fn selection_and_attachments() {
    let choice = |value: &str| json!({ "value": value, "name": value.to_uppercase() });
    let options = json!([
        { "type": "select", "id": "m", "category": "model", "currentValue": "a", "options": [{ "options": [choice("a")] }, choice("b")] },
        { "type": "select", "id": "thought_level", "category": null, "currentValue": "lo", "options": [choice("lo"), choice("hi")] },
        { "type": "boolean", "id": "z" }, null,
        { "type": "select", "id": "mode", "currentValue": "plan", "options": [choice("default"), choice("auto")] },
    ]);
    let s = scripted(initialize(), json!({ "sessionId": "s", "configOptions": options })).await;
    let opened = s.start_session(StartSessionInput { runtime_mode: RuntimeMode::Auto, model_selection: model("default"), ..s.start() }).await.unwrap();
    assert_eq!(opened.model.as_deref(), Some("a"));
    let unknown = s.send_turn(SendTurnInput { model_selection: Some(model("zz")), ..turn("x") }).await.unwrap_err();
    assert_eq!(unknown.message(), "The selected Antigravity model is unavailable. Refresh models or change the selection.");

    s.cwd.write("image", "héllo");
    let file = |name: &str, mime: &str, size: Option<i64>| -> AttachmentRef {
        json::from_value(json!({ "type": "file", "id": "i", "name": name, "mimeType": mime, "sizeBytes": size })).unwrap()
    };
    let options = vec![ProviderOptionSelection { id: "thought_level".to_owned(), value: "hi".into(), origin: rt::Origin::new() }];
    let input = json!([{ "id": "$id", "result": { "stopReason": "end_turn" } }]).to_string();
    let prompted = s.send_turn(SendTurnInput {
        model_selection: Some(ModelSelection { options: Some(options), ..model("b") }),
        attachments: vec![
            file("text", "text/plain", Some(6)),
            file("pdf", "application/pdf", Some(6)),
            file("bin", "application/x", Some(6)),
            AttachmentRef::image("i", "gif", "image/gif", 6),
            file("audio", "audio/wav", Some(6)),
            file("nosize", "text/plain", None),
            AttachmentRef::image("i", "big", "image/png", 50 * 1024 * 1024),
        ],
        ..turn(&input)
    });
    prompted.await.unwrap();
    s.rows("turn.completed").await;
    let sent = s.sent();
    let set = |id: &str, value: &str| json!({ "sessionId": "s", "configId": id, "value": value });
    assert_eq!([&sent[1]["params"], &sent[2]["params"], &sent[3]["params"]], [&set("m", "b"), &set("thought_level", "hi"), &set("mode", "auto")]);
    let path = s.cwd.join("image");
    let uri = format!("file://{path}");
    let prompt = json!([
        { "type": "text", "text": format!("{input}\n\nAttached files:\n- bin: {path}\n- gif: {path}\n- nosize: {path}\n- big: {path}") },
        { "type": "resource", "resource": { "uri": uri, "mimeType": "text/plain", "text": "héllo" } },
        { "type": "resource", "resource": { "uri": uri, "mimeType": "application/pdf", "blob": "aMOpbGxv" } },
        { "type": "audio", "mimeType": "audio/wav", "data": "aMOpbGxv" },
    ]);
    assert_eq!(sent[4]["params"]["prompt"], prompt);
    s.done().await;
}

/// what opens, and what each refused opening is told as; a conversation that was named is closed again
#[rt::test]
async fn openings() {
    let cursor = |version: i64| Some(json!({ "schemaVersion": version, "sessionId": "r" }));
    let with = |key: &str, value: Value| {
        let mut init = initialize();
        init[key] = value;
        init
    };
    let agent = |fields: Value| with("agentInfo", fields);
    let name = "Antigravity ACP Server";
    let able = json!({ "sessionCapabilities": { "resume": true, "close": true } });
    let ours = "Expected Google's Antigravity ACP v1 server. Check the agy installation.";
    let bad_id = "Invalid Antigravity session id.";
    let old = "antigravity 1.5.0 is too old for chat: version 1.5.1 or newer is required. Update it from Settings → Agents.";
    let (new, resume, close) = ("session/new", "session/resume", "session/close");
    let open = json!({ "sessionId": "s" });
    let cases = [
        (initialize(), json!({}), cursor(1), Ok("r"), vec![resume, close]),
        (with("agentCapabilities", able), json!({}), cursor(1), Ok("r"), vec![resume, close]),
        (initialize(), open.clone(), cursor(2), Ok("s"), vec![new, close]),
        (agent(json!({ "name": name })), open.clone(), None, Ok("s"), vec![new, close]),
        (with("agentCapabilities", Value::Null), open.clone(), cursor(1), Err("Update Antigravity to resume this chat."), vec![]),
        (initialize(), open.clone(), cursor(1), Err(bad_id), vec![resume, close]),
        (initialize(), Value::Null, None, Err(bad_id), vec![new]),
        (Value::Null, open.clone(), None, Err(ours), vec![]),
        ("x".into(), open.clone(), None, Err(ours), vec![]),
        (agent(json!({ "name": name, "version": "1.5.0" })), open.clone(), None, Err(old), vec![]),
    ];
    for (init, open, resume_cursor, expected, calls) in cases {
        let s = scripted(init, open).await;
        let opened = s.start_session(StartSessionInput { model_selection: model("default"), resume_cursor: resume_cursor.clone(), ..s.start() }).await;
        let opened = opened.map(|session| session.resume_cursor.unwrap()).map_err(|error| error.message().to_owned());
        assert_eq!(opened, expected.map(|id| json!({ "schemaVersion": 1, "sessionId": id })).map_err(str::to_owned));
        s.stop_session("t", StopSessionOptions::default()).await.unwrap();
        assert!(!s.has_session("t"));
        s.stop_all().await.unwrap();
        let rows = s.rows("").await;
        match expected {
            Err(_) => assert_eq!(rows, [] as [Value; 0]),
            Ok(id) => {
                let payload = if id == "r" { json!({ "resume": resume_cursor }) } else { json!({}) };
                assert_eq!(rows.iter().map(|row| row["payload"].clone()).collect::<Vec<_>>(), [payload, json!({ "state": "ready" }), json!({ "providerThreadId": id })]);
            }
        }
        assert_eq!(s.sent().iter().map(|frame| frame["method"].clone()).collect::<Vec<_>>(), calls);
        s.done().await;
    }
}

/// reading the catalogue selects every model once and leaves the original selected
#[rt::test]
async fn catalogue_restores_the_model() {
    let options = json!([{ "type": "select", "id": "model", "currentValue": "a", "options": [{ "value": "a", "name": "A" }, { "value": "b", "name": "B" }] }]);
    let s = scripted(initialize(), json!({ "sessionId": "s", "configOptions": options })).await;
    let status = s.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    let model = |slug: &str, name: &str, is_default: bool| json!({ "slug": slug, "name": name, "autoCompact": { "key": slug }, "isDefault": is_default, "capabilities": null });
    assert_eq!(json::to_value(&status.models), json!([model("a", "A", true), model("b", "B", false)]));
    assert_eq!((status.version.as_deref(), status.message), (Some("1.5.30"), None));
    let calls: Vec<Map<String, Value>> = s.sent().iter().map(|frame| frame["params"].as_object().unwrap().clone()).collect();
    assert_eq!(calls.iter().map(|params| params.get("value").cloned()).collect::<Vec<_>>(), [None, Some("b".into()), Some("a".into()), None]);
    let left = rt::fs::sync::readdir(s.cwd.path()).unwrap();
    assert!(!left.iter().any(|name| name.starts_with("agy-catalog-")), "{left:?}");
    s.done().await;
}
