//! Port of apps/daemon/src/mcp/tools/visuals.providers.test.ts
//!
//! `html_render` and `html_preview` through every provider (design 2026-10-14 §1.5, §2.1, §2.5): the catalog tool's REAL result, as THE executor
//! answers a chat caller, carried in each provider's own recorded frame shape, through the adapter's normaliser and the host's ingestion (with
//! the chat catalog's names, as the host passes its tool names) to the rows `events.ndjson` persists and the wire carries.
//!
//! An `html_render` row is a `visual` row exactly when `html_render_reference_of_activity_payload` reads its reference.
//!
//! Frames are the providers' recorded ones with the tool swapped in:
//! - Claude: fixture `claude/02-tool-read-auto-allowed.ndjson`, its `Read` call renamed `mcp__orquester__…` and its `tool_result` replaced by
//!   what the CLI makes of an MCP result (text blocks; an image as a base64 `source`, per the CLI's own MCP-content mapping);
//! - Codex: `codex/15-mcp-elicitation-approval.ndjson`'s `serena` `mcpToolCall` started/completed pair, server `orquester`;
//! - OpenCode: `opencode/03-permission-ask-reply-once.ndjson`'s tool part lifecycle, the tool `orquester-<16 hex>_…` with OpenCode's MCP result
//!   mapping (text joined into `output`, images as data-URL `attachments`, from the 1.18.34 bundle);
//! - Grok: `grok/32-mcp-use-tool-call.ndjson`'s `use_tool` call: `use_tool` start, the `UseTool` update, and the end `rawOutput {type: "MCP",
//!   output: {OkayOutput}}` with NO ACP `content`, `OkayOutput` being the result text, a newline, and the structured JSON.
use crate::support::{approvals, chat_of, execute};
use claude_sdk::SDKMessage;
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{FixtureLineKind, counting_ids, fixed_clock, read_claude_fixture};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use orq_adapter_codex_3::agent_host::adapters::codex::usage::CodexUsageTracker;
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::as_raw_event;
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{CreateSessionStateInput, create_session_state};
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::{CodexNormaliser, CodexNormaliserOptions};
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::GrokNormalizer;
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::{GrokEventStamp, GrokNormalizerDeps};
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::{NormalizeContext, normalize_open_code_event};
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::open_code_session_tools_server_name;
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HtmlRenderReference, RuntimeEvent, RuntimeMode, ThreadActivityItem, html_render_reference_of_activity_payload, session_tool_name_of_data,
    slim_activity_payload,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    HtmlConsoleLevel, HtmlConsoleMessage, HtmlPreview, HtmlScreenshot, HtmlScreenshotMimeType,
};
use orq_html_preview_1::agent_host::adapters::grok::fixtures::{agent_frames, read_capture};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{Audience, ThreadCaller};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::testing::fixture;
use rt::{json, str16};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::LazyLock;

const THREAD: &str = "thread-1";

fn reference() -> HtmlRenderReference {
    HtmlRenderReference {
        attachment_id: "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html".into(),
        title: "Revenue by quarter".into(),
        height: 420,
        heights: Some(vec![(320, 610), (728, 420), (1144, 380)]),
    }
}
fn render_args() -> Value {
    json!({"html": "<!doctype html><p>chart</p>", "title": "Revenue by quarter", "height": 420})
}
fn preview_args() -> Value {
    json!({"html": "<!doctype html><p>chart</p>", "width": 728})
}
/// A screenshot-sized PNG payload (about 300 KB decoded).
static PNG: LazyLock<String> = LazyLock::new(|| {
    let head = "iVBORw0KGgoAAAANSUhEUgAAAtgAAAEs";
    format!("{head}{}", "Q".repeat(400_000 - head.len()))
});

/// A catalog tool's own answer, through the executor, as it goes over the wire.
async fn tool_result(name: &str, args: Value) -> Value {
    let api = FakeDaemonApi::new().on_publish_html(|_| Ok(reference())).on_preview_html(|_| {
        Ok(HtmlPreview {
            screenshot: HtmlScreenshot { data: PNG.clone(), mime_type: HtmlScreenshotMimeType::Png, width: 728, height: 300 },
            width: 728,
            content_height: 300,
            captured_height: 300,
            console_messages: vec![HtmlConsoleMessage { level: HtmlConsoleLevel::Log, text: "ready".into() }],
            missing_images: None,
            images_outside_project: None,
        })
    });
    let caller = ThreadCaller {
        thread_id: THREAD.into(),
        title: "Charts".into(),
        cwd: "/w/ws/p".into(),
        call_id: "c".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        ..chat_of("")
    };
    let result = execute(&approvals(None), &api, caller, name, args).await;
    assert_eq!(result.is_error, None);
    json::to_value(&result)
}
async fn rendered() -> Value {
    tool_result("html_render", render_args()).await
}
async fn previewed() -> Value {
    tool_result("html_preview", preview_args()).await
}

fn blocks(result: &Value) -> &[Value] {
    result["content"].as_array().unwrap()
}
fn text_of(result: &Value) -> String {
    blocks(result).iter().filter(|block| block["type"] == "text").map(|block| block["text"].as_str().unwrap()).collect::<Vec<_>>().join("\n")
}

struct Rows {
    rows: Vec<Rc<ThreadActivityItem>>,
    completed: Rc<ThreadActivityItem>,
}

/// Ingest runtime events as the host does, and answer the persisted rows of `item_id`.
async fn ingest(events: Vec<RuntimeEvent>, item_id: &str) -> Rows {
    let sink = RecordingSink::new();
    let names = catalog_for(Audience::Chat).iter().map(|tool| tool.name.to_owned()).collect();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        session_tool_names: Some(Rc::new(names)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    for event in events {
        ingestion.ingest(Rc::new(event)).await.unwrap();
    }
    ingestion.drain(Default::default()).await.unwrap();
    let mut rows: Vec<_> = sink.activities().into_iter().map(|event| event.payload.activity).collect();
    rows.retain(|activity| activity.payload["toolUseId"] == item_id);
    assert!(!rows.is_empty(), "no row for {item_id}");
    let completed = rows.iter().find(|row| row.activity_kind == "tool.completed").cloned();
    let completed = completed
        .unwrap_or_else(|| panic!("no tool.completed for {item_id}: {:?}", rows.iter().map(|row| &row.activity_kind).collect::<Vec<_>>()));
    Rows { rows, completed }
}

/// The persisted render row reads the reference, and so does the wire's slim of it (twice).
fn assert_visual(rows: &Rows) {
    for row in &rows.rows {
        assert_eq!(row.payload["itemType"], "mcp_tool_call", "{}", row.activity_kind);
        assert_eq!(session_tool_name_of_data(&row.payload["data"]), Some("html_render"), "{}", row.activity_kind);
    }
    let payload = &rows.completed.payload;
    assert_eq!(payload["status"], "completed");
    assert_eq!(html_render_reference_of_activity_payload(payload), Some(reference()));
    let wire = slim_activity_payload(payload);
    assert_eq!(html_render_reference_of_activity_payload(&wire), Some(reference()));
    assert_eq!(html_render_reference_of_activity_payload(&slim_activity_payload(&wire)), Some(reference()));
}

/// No persisted preview row holds the screenshot, every one stays small, and the measurements stay.
fn assert_no_screenshot(rows: &Rows) {
    for row in &rows.rows {
        let text = json::stringify(&row.payload);
        assert!(!text.contains(&PNG[..1000]), "{} persisted the PNG", row.activity_kind);
        assert!(str16::len(&text) < 20_000, "{}: {} bytes", row.activity_kind, text.len());
        assert_eq!(session_tool_name_of_data(&row.payload["data"]), Some("html_preview"));
    }
    assert!(json::stringify(&rows.completed.payload).contains("contentHeight"), "the measurements stay");
}

/// `prefix-1`, `prefix-2`, …
fn counter(prefix: &'static str) -> impl Fn() -> String {
    let n = Cell::new(0);
    move || {
        n.set(n.get() + 1);
        format!("{prefix}{}", n.get())
    }
}

/// The JSON lines of a capture.
fn records(file: &str) -> Vec<Value> {
    fixture(file).lines().filter(|line| !line.trim().is_empty()).map(|line| json::parse(line).unwrap()).collect()
}

// --- Claude ---

const CLAUDE_CALL: &str = "toolu_01FBhJ4wLVN7hz7KLvfUhams";

/// What the Claude CLI makes of an MCP result in its `tool_result` block.
fn claude_content(result: &Value) -> Value {
    let block = |block: &Value| match block["type"].as_str() {
        Some("image") => json!({"type": "image", "source": {"type": "base64", "media_type": block["mimeType"], "data": block["data"]}}),
        _ => json!({"type": "text", "text": block["text"]}),
    };
    blocks(result).iter().map(block).collect()
}

fn claude_events(tool: &str, args: &Value, result: &Value) -> Vec<RuntimeEvent> {
    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new(THREAD, fixed_clock(None), counting_ids()));
    let mut events = Vec::new();
    let mut read_block_index: Option<Value> = None;
    let mut fed_input = false;
    for line in read_claude_fixture("02-tool-read-auto-allowed.ndjson") {
        if line.kind == FixtureLineKind::Input {
            let turn_id = line.data["uuid"].as_str().unwrap().to_owned();
            events.extend(normalizer.begin_turn(ClaudeTurnStart { anchor_uuid: Some(turn_id.clone()), turn_id, ..Default::default() }));
            continue;
        }
        if line.kind != FixtureLineKind::SdkMessage {
            continue;
        }
        let mut message = line.data;
        match message["type"].as_str() {
            Some("stream_event") => {
                let event = &mut message["event"];
                let is_read = Some(&event["index"]) == read_block_index.as_ref();
                match event["type"].as_str() {
                    Some("content_block_start") if event["content_block"]["id"] == CLAUDE_CALL => {
                        event["content_block"]["name"] = json!(tool);
                        read_block_index = Some(event["index"].clone());
                    }
                    Some("content_block_delta") if is_read && event["delta"]["type"] == "input_json_delta" => {
                        // The call's whole input streams as one delta.
                        if fed_input {
                            continue;
                        }
                        event["delta"]["partial_json"] = json!(json::stringify(args));
                        fed_input = true;
                    }
                    Some("content_block_stop") if is_read => read_block_index = None,
                    _ => {}
                }
            }
            Some("assistant") => {
                for block in message["message"]["content"].as_array_mut().unwrap() {
                    if block["type"] == "tool_use" && block["id"] == CLAUDE_CALL {
                        block["name"] = json!(tool);
                        block["input"] = args.clone();
                    }
                }
            }
            Some("user") => {
                let mut answered = false;
                for block in message["message"]["content"].as_array_mut().unwrap() {
                    if block["type"] == "tool_result" && block["tool_use_id"] == CLAUDE_CALL {
                        block["content"] = claude_content(result);
                        answered = true;
                    }
                }
                if answered {
                    message["tool_use_result"] = claude_content(result);
                }
            }
            _ => {}
        }
        events.extend(normalizer.handle_message(&SDKMessage::new(message)));
    }
    events
}

// --- Codex ---

const CODEX_CALL: &str = "call_RQtUSyd2ORQJwZCCcjYZWCMV";

fn codex_events(tool: &str, args: &Value, result: &Value) -> Vec<RuntimeEvent> {
    let normaliser = CodexNormaliser::new(CodexNormaliserOptions { usage: Rc::new(CodexUsageTracker::new()), ..Default::default() });
    let next_id = counter("cx-");
    let mut events = Vec::new();
    for record in records("codex/15-mcp-elicitation-approval.ndjson") {
        let frame = &record["frame"];
        let Some(method) = frame["method"].as_str().filter(|_| record["dir"] == "recv" && frame["id"].is_null()) else { continue };
        let mut params = frame["params"].clone();
        let item = params.get_mut("item");
        // The turn and this one call; the fixture's other items stay out.
        if item.as_ref().is_some_and(|item| item["id"] != CODEX_CALL)
            || !["turn/started", "item/started", "item/completed", "turn/completed"].contains(&method)
        {
            continue;
        }
        if let Some(item) = item {
            item["server"] = json!("orquester");
            item["tool"] = json!(tool);
            item["arguments"] = args.clone();
            if method == "item/completed" {
                item["result"] = result.clone();
                item["result"]["_meta"] = Value::Null;
            }
        }
        let drafts = normaliser.notification(method, &params).unwrap();
        events.extend(drafts.into_iter().map(|draft| draft.stamp(next_id(), THREAD.into(), "2026-09-21T00:00:00.000Z".into())));
    }
    events
}

// --- OpenCode ---

const OPENCODE_CALL: &str = "tool_bash_hUFbWmc0v5dvHJZ6lgfR";

/// OpenCode's MCP result mapping: text joined into `output`, images as data-URL attachments.
fn open_code_state(result: &Value) -> Value {
    let mut state = json!({"output": text_of(result)});
    let attachments: Vec<Value> = blocks(result)
        .iter()
        .filter(|block| block["type"] == "image")
        .map(|block| {
            let mime = block["mimeType"].as_str().unwrap();
            json!({"type": "file", "mime": mime, "url": format!("data:{mime};base64,{}", block["data"].as_str().unwrap())})
        })
        .collect();
    if !attachments.is_empty() {
        state["attachments"] = attachments.into();
    }
    state
}

fn open_code_events(tool: &str, args: &Value, result: &Value) -> Vec<RuntimeEvent> {
    let qualified = format!("{}_{tool}", open_code_session_tools_server_name(THREAD));
    let mut parts = records("opencode/03-permission-ask-reply-once.ndjson");
    parts.retain(|record| {
        let data = &record["data"];
        record["kind"] == "sse" && data["type"] == "message.part.updated" && data["properties"]["part"]["callID"] == OPENCODE_CALL
    });
    assert!(parts.len() >= 2);
    let mut state = create_session_state(CreateSessionStateInput {
        thread_id: THREAD.into(),
        open_code_session_id: parts[0]["data"]["properties"]["part"]["sessionID"].as_str().unwrap().into(),
        directory: "/repo".into(),
        runtime_mode: RuntimeMode::FullAccess,
        context_max_tokens: None,
    });
    state.active_turn_id = Some("turn-1".into());
    let ctx = NormalizeContext { event_id: Rc::new(counter("oc-")), now_iso: Rc::new(|| "2026-09-21T00:00:00.000Z".into()) };
    let mut events = Vec::new();
    for record in parts {
        let mut data = record["data"].clone();
        let part = &mut data["properties"]["part"];
        part["tool"] = json!(qualified);
        part["state"]["input"] = args.clone();
        if part["state"]["status"] == "completed" {
            let state = part["state"].as_object_mut().unwrap();
            json::spread(state, &open_code_state(result));
            json::spread(state, &json!({"title": "", "metadata": {"truncated": false}}));
        }
        events.extend(normalize_open_code_event(&mut state, &as_raw_event(&data).unwrap(), &ctx).events);
    }
    events
}

// --- Grok ---

const GROK_CALL: &str = "call-a0c1eb77-5628-4b27-8ca9-1061c28e4d33-1";

/// Grok's `OkayOutput` for an MCP result, as recorded: the text, a newline, the structured JSON.
fn grok_okay_output(result: &Value) -> String {
    let text = text_of(result);
    match result.get("structuredContent") {
        None => text,
        Some(structured) => format!("{text}\n{}", json::stringify(structured)),
    }
}

fn grok_events(tool: &str, args: &Value, result: &Value) -> Vec<RuntimeEvent> {
    // Fixture 32's call (an `apps__show_widget` call through `use_tool`, grok 1.0.46): the same frames, the tool and its arguments swapped in,
    // the output joined as the CLI joins it. The captured call carried an MCP Apps `_meta.ui`, which the session tools' results never do.
    let frames: Vec<Value> = agent_frames(&read_capture("32-mcp-use-tool-call.ndjson"))
        .into_iter()
        .filter(|entry| entry.method.as_deref() == Some("session/update"))
        .map(|entry| entry.params.unwrap())
        .filter(|params| params["update"]["toolCallId"] == GROK_CALL)
        .collect();
    assert_eq!(frames.len(), 3, "tool_call, the retitling update, the end");
    let next = Rc::new(counter(""));
    let stamp = next.clone();
    let deps = GrokNormalizerDeps {
        thread_id: THREAD.into(),
        stamp: Rc::new(move || GrokEventStamp { event_id: format!("gk-{}", stamp()), created_at: "2026-09-24T00:00:00.000Z".into() }),
        uuid: Rc::new(move || format!("u{}", next())),
        active_turn_id: Rc::new(|| Some("turn-1".into())),
        plan_host: PlanPathHost { platform: "linux".into(), env: [("GROK_HOME".to_owned(), "~/home".to_owned())].into_iter().collect() },
        launch_nonce: "launch-1".into(),
        known_goal: None,
        now: None,
        debug: None,
    };
    let normalizer = GrokNormalizer::new(deps, frames[0]["sessionId"].as_str().unwrap());
    normalizer.begin_turn();
    let mut events = Vec::new();
    for params in &frames {
        let mut frame = json::parse(&json::stringify(params).replace("apps__show_widget", &format!("orquester__{tool}"))).unwrap();
        let update = frame["update"].as_object_mut().unwrap();
        if let Some(input) = update.get_mut("rawInput") {
            input["tool_input"] = args.clone();
        }
        if let Some(output) = update.get_mut("rawOutput") {
            assert_eq!(output["output"]["OkayOutput"], "widget shown\n{\"n\":1}", "the captured join");
            output["tool_name"] = json!(tool);
            output["server_name"] = json!("orquester");
            output["output"] = json!({"OkayOutput": grok_okay_output(result)});
            update.shift_remove("_meta");
        }
        events.extend(normalizer.handle_session_update(&frame));
    }
    events
}

// html_render lands as a visual row on every provider

/// html_render lands as a visual row on every provider: Claude
#[rt::test]
async fn html_render_is_a_visual_row_on_claude() {
    assert_visual(&ingest(claude_events("mcp__orquester__html_render", &render_args(), &rendered().await), CLAUDE_CALL).await);
}

/// html_render lands as a visual row on every provider: Codex
#[rt::test]
async fn html_render_is_a_visual_row_on_codex() {
    assert_visual(&ingest(codex_events("html_render", &render_args(), &rendered().await), CODEX_CALL).await);
}

/// html_render lands as a visual row on every provider: OpenCode
#[rt::test]
async fn html_render_is_a_visual_row_on_opencode() {
    assert_visual(&ingest(open_code_events("html_render", &render_args(), &rendered().await), OPENCODE_CALL).await);
}

/// html_render lands as a visual row on every provider: Grok
#[rt::test]
async fn html_render_is_a_visual_row_on_grok() {
    assert_visual(&ingest(grok_events("html_render", &render_args(), &rendered().await), GROK_CALL).await);
}

// html_preview's screenshot never reaches events.ndjson

/// html_preview's screenshot never reaches events.ndjson: Claude
#[rt::test]
async fn html_preview_keeps_no_screenshot_on_claude() {
    assert_no_screenshot(&ingest(claude_events("mcp__orquester__html_preview", &preview_args(), &previewed().await), CLAUDE_CALL).await);
}

/// html_preview's screenshot never reaches events.ndjson: Codex
#[rt::test]
async fn html_preview_keeps_no_screenshot_on_codex() {
    assert_no_screenshot(&ingest(codex_events("html_preview", &preview_args(), &previewed().await), CODEX_CALL).await);
}

/// html_preview's screenshot never reaches events.ndjson: OpenCode
#[rt::test]
async fn html_preview_keeps_no_screenshot_on_opencode() {
    assert_no_screenshot(&ingest(open_code_events("html_preview", &preview_args(), &previewed().await), OPENCODE_CALL).await);
}

/// html_preview's screenshot never reaches events.ndjson: Grok, even were its output text to carry the image bytes
#[rt::test]
async fn html_preview_keeps_no_screenshot_on_grok() {
    // How Grok renders an MCP image into `OkayOutput` is unrecorded; a text that carried the base64 is the worst case: the run is dropped whole.
    let mut with_bytes = previewed().await;
    with_bytes["content"][0] = json!({"type": "text", "text": *PNG});
    assert_no_screenshot(&ingest(grok_events("html_preview", &preview_args(), &with_bytes), GROK_CALL).await);
}

/// a user's own MCP server keeps its result as before (no session tool, no bounding)
#[rt::test]
async fn a_users_own_mcp_server_keeps_its_result() {
    let mut events = codex_events("html_preview", &preview_args(), &previewed().await);
    let mut renamed = 0;
    for event in &mut events {
        let mut value = json::to_value(&*event);
        if value["payload"]["data"]["server"] == "orquester" {
            value["payload"]["data"]["server"] = json!("orquester_remote");
            *event = json::from_value(value).unwrap();
            renamed += 1;
        }
    }
    assert!(renamed > 0, "the call names its server");
    let rows = ingest(events, CODEX_CALL).await;
    assert_eq!(session_tool_name_of_data(&rows.completed.payload["data"]), None);
    assert!(json::stringify(&rows.completed.payload).contains(&PNG[..1000]));
}
