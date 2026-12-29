//! Port of apps/daemon/src/agent-host/session-tools/secret-redaction.test.ts
//!
//! `request_secret` end to end: the value reaches the requesting call, and nothing the host persists or serves.
//!
//! The daemon's real tool (the catalog's, through the executor) answers a call through the host's real session-tools service; each provider's REAL
//! normaliser then reports that result the way its protocol carries it (Claude's `tool_result`, Codex's `mcpToolCall` item, Grok's ACP
//! `tool_call_update`, OpenCode's tool part); the real ingestion writes it through the orchestrator to the real store and the real SQLite index. Every
//! byte under the store's root, every read the host serves (snapshot, full item, tool output, search) and every log line is then searched for the
//! value. Each provider runs twice: with the host's memory of the value (the live path) and without it (a host that restarted between the answer and
//! the provider's report: the structural strip alone).
use crate::common::*;
use claude_sdk::SDKMessage;
use mcp_sdk::types::CallToolResult;
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{FixtureLineKind, counting_ids, fixed_clock, read_claude_fixture};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::as_raw_event;
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{CreateSessionStateInput, create_session_state};
use orq_adapter_codex_4::agent_host::adapters::codex::items::{ClassifiedItem, classify_item};
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::GrokNormalizer;
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::{GrokEventStamp, GrokNormalizerDeps};
use orq_adapter_opencode_1::agent_host::adapters::opencode::normalize::{NormalizeContext, normalize_open_code_event};
use orq_agent_chat_2::agent_chat::secret_requests::{SecretAnswer, SecretRequestRegistry, SecretRequestRegistryOptions};
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions};
use orq_agent_host_2::agent_host::orchestration::testing::{RecordingLogger, create_recording_logger, create_test_host_on};
use orq_agent_host_2::agent_host::session_tools::secret_redaction::{SessionSecretRedactor, is_distinctive_secret};
use orq_agent_host_index_1::agent_host::index::{ThreadIndex, ThreadIndexOptions, create_thread_index};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionLogger, IngestionOptions, create_ingestion};
use orq_agent_host_boxes_1::agent_host::adapter::LogDetail;
use orq_agent_host_session_tools_2::agent_host::session_tools::definitions::known_session_tool_names;
use orq_agent_host_session_tools_2::agent_host::session_tools::forwarder::ManifestAnswer;
use orq_agent_host_session_tools_2::agent_host::session_tools::{CreateSessionToolsHostOptions, SessionToolsCallInput, create_session_tools_host};
use orq_agent_host_store_1::agent_host::store::{AgentThreadStore, ThreadStoreOptions, create_thread_store};
use orq_auth_1::session_tools::testing::{TestCallContext, execute_test_chat_call};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::ToolCall;
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::json::stringify;

/// Matches no redaction pattern of `support/stderr.rs`: only this feature can mask it.
const VALUE: &str = "correct-horse-battery-staple-4711";
const AT: &str = "2026-10-14T10:00:00.000Z";

fn args() -> Value {
    json!({ "name": "DEPLOY_KEY", "prompt": "Paste the deploy key.", "purpose": "Push the release" })
}

/// The daemon's real `request_secret`, answered by "the user" as soon as its card opens.
async fn answered_call(thread_id: &str, redactor: &Rc<SessionSecretRedactor>, remember: bool) -> CallToolResult {
    let opened = Rc::<RefCell<Vec<AgentChatSecretRequestEventPayload>>>::default();
    let slot = Rc::<RefCell<Option<Rc<SecretRequestRegistry>>>>::default();
    let (cards, answering) = (opened.clone(), slot.clone());
    let registry = SecretRequestRegistry::new(SecretRequestRegistryOptions::new(move |payload| {
        cards.borrow_mut().push(payload.clone());
        if payload.open {
            let registry = answering.borrow().clone().unwrap();
            rt::spawn(async move {
                rt::promise::tick().await;
                registry.answer(&payload.id, &payload.request.request_id, SecretAnswer::Provide { value: VALUE.into() }).await
            })
            .detach();
        }
    }));
    *slot.borrow_mut() = Some(registry.clone());
    let secret_requests = registry.clone();
    let mut options = CreateSessionToolsHostOptions::new(
        Rc::new(move |call, signal| {
            let secret_requests = secret_requests.clone();
            Box::pin(async move {
                let context = TestCallContext {
                    thread_id: call.thread_id,
                    project_path: "/work/project".into(),
                    cwd: "/work/project".into(),
                    agent_id: orq_config_3::config_pkg::AgentAdapterId::Claude,
                    call_id: call.call_id,
                    signal,
                    api: FakeDaemonApi::new(),
                    secret_requests: Some(secret_requests),
                    delivered: None,
                    now: Rc::new(rt::time::now_ms),
                };
                execute_test_chat_call(&catalog_for(Audience::Chat), ToolCall::new(call.name, call.arguments), context).await
            })
        }),
        Rc::new(|_| Box::pin(async { ManifestAnswer::Legacy })),
    );
    if remember {
        let redactor = redactor.clone();
        options.on_secret_values = Some(Rc::new(move |id, values| redactor.remember(id, values)));
    }
    let host = create_session_tools_host(options);
    let call = SessionToolsCallInput { thread_id: thread_id.into(), name: "request_secret".into(), arguments: args(), call_id: None, signal: None };
    let result = host.call(call).await;
    host.stop().await;
    slot.borrow_mut().take();
    // The bus never carried it.
    assert!(!stringify(&*opened.borrow()).contains(VALUE));
    result
}

fn result_text(result: &CallToolResult) -> String {
    to_value(result)["content"][0]["text"].as_str().unwrap().to_owned()
}

// Each provider's report of the call, through its real normaliser

/// Fixture 02's first `Read` call, captured whole, re-aimed at `request_secret` with this result.
const CLAUDE_CALL: &str = "toolu_01VQm59wRkdm9WX5rYRBzkrD";

fn claude_events(thread_id: &str, result: &CallToolResult) -> Vec<RuntimeEvent> {
    fn reaim(value: Value, content: &Value) -> Value {
        match value {
            Value::Array(items) => items.into_iter().map(|item| reaim(item, content)).collect(),
            Value::Object(fields) => {
                let mut record: serde_json::Map<String, Value> = fields.into_iter().map(|(key, entry)| (key, reaim(entry, content))).collect();
                let is = |record: &serde_json::Map<String, Value>, key: &str, value: &str| record.get(key).is_some_and(|found| found == value);
                if is(&record, "type", "tool_use") && is(&record, "id", CLAUDE_CALL) {
                    record.insert("name".into(), "mcp__orquester__request_secret".into());
                    record.insert("input".into(), args());
                } else if is(&record, "type", "tool_result") && is(&record, "tool_use_id", CLAUDE_CALL) {
                    record.insert("content".into(), content.clone());
                } else if is(&record, "type", "user") && record.contains_key("tool_use_result") {
                    // The SDK's own copy of the result rides beside the block.
                    record.insert("tool_use_result".into(), content.clone());
                }
                Value::Object(record)
            }
            value => value,
        }
    }
    let content = to_value(result)["content"].clone();
    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new(thread_id, fixed_clock(None), counting_ids()));
    let mut events = vec![];
    for line in read_claude_fixture("02-tool-read-auto-allowed.ndjson") {
        match line.kind {
            FixtureLineKind::Input => {
                let uuid = line.data["uuid"].as_str().unwrap_or("turn-1").to_owned();
                events.extend(normalizer.begin_turn(ClaudeTurnStart { turn_id: uuid.clone(), anchor_uuid: Some(uuid), ..Default::default() }));
            }
            FixtureLineKind::SdkMessage => events.extend(normalizer.handle_message(&SDKMessage::new(reaim(line.data, &content)))),
            _ => {}
        }
    }
    events.retain(|event| event.item_id.as_deref() == Some(CLAUDE_CALL));
    events
}

/// An item event's payload, as the Codex adapter's event carries it.
fn classified(item: &ClassifiedItem) -> Value {
    let mut payload = json!({ "itemType": item.item_type });
    let fields = [("status", item.status.map(|status| to_value(&status))), ("title", item.title.as_ref().map(to_value)), ("detail", item.detail.as_ref().map(to_value))];
    for (key, value) in fields.into_iter().chain([("data", item.data.clone()), ("truncated", item.truncated.then_some(json!(true)))]) {
        if let Some(value) = value {
            payload[key] = value;
        }
    }
    payload
}

fn codex_events(thread_id: &str, result: &CallToolResult) -> Vec<RuntimeEvent> {
    let answer = to_value(result);
    let item = json!({
        "type": "mcpToolCall", "id": "call_secret", "server": "orquester", "tool": "request_secret", "status": "completed", "arguments": args(),
        "appContext": null, "result": { "content": answer["content"], "structuredContent": answer["structuredContent"], "_meta": null },
        "error": null, "durationMs": 1200, "readOnlyHint": false,
    });
    let mut running = item.clone();
    running["status"] = json!("inProgress");
    running["result"] = Value::Null;
    let envelope = |r#type: &str, payload: Value, n: usize| {
        runtime_event(json!({
            "eventId": format!("codex-{n}"), "threadId": thread_id, "createdAt": AT, "type": r#type, "itemId": "call_secret", "turnId": "turn-1",
            // The adapter keeps the provider's frame beside the event.
            "raw": { "source": "codex.app-server.notification", "method": "item/completed", "payload": { "item": item } },
            "payload": payload,
        }))
    };
    vec![
        envelope("item.started", classified(&classify_item(&running, None)), 1),
        envelope("item.completed", classified(&classify_item(&item, None)), 2),
    ]
}

fn grok_events(thread_id: &str, result: &CallToolResult) -> Vec<RuntimeEvent> {
    let session = "01a0c1a7-1185-7171-9447-3aa38569088c";
    let counter = Rc::new(Cell::new(0));
    let next = move || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let stamps = next.clone();
    let grok = GrokNormalizer::new(
        GrokNormalizerDeps {
            thread_id: thread_id.into(),
            stamp: Rc::new(move || GrokEventStamp { event_id: format!("g{}", stamps()), created_at: AT.into() }),
            uuid: Rc::new(move || format!("gu{}", next())),
            active_turn_id: Rc::new(|| Some("turn-1".into())),
            plan_host: PlanPathHost { platform: "linux".into(), env: IndexMap::from([("GROK_HOME".to_owned(), "~/home".to_owned())]) },
            launch_nonce: "launch-1".into(),
            known_goal: None,
            now: None,
            debug: None,
        },
        session,
    );
    grok.begin_turn();
    let frame = |update: Value| json!({ "sessionId": session, "update": update, "_meta": { "promptId": "prompt-1" } });
    // Every captured call names its tool and kind here (fixtures under `test/fixtures/grok/`).
    let tool = json!({ "version": 1, "name": "orquester__request_secret", "kind": "other", "namespace": "orquester", "read_only": false });
    let meta = json!({ "x.ai/tool": tool });
    let mut raw_output = json!({ "type": "Mcp" });
    for (key, value) in result.structured_content.iter().flatten() {
        raw_output[key] = value.clone();
    }
    let mut events = grok.handle_session_update(&frame(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-secret", "title": "orquester__request_secret", "rawInput": args(), "_meta": meta,
    })));
    events.extend(grok.handle_session_update(&frame(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-secret", "status": "completed", "_meta": meta,
        "content": [{ "type": "content", "content": { "type": "text", "text": result_text(result) } }],
        "rawOutput": raw_output,
    }))));
    events
}

fn open_code_events(thread_id: &str, result: &CallToolResult) -> Vec<RuntimeEvent> {
    let session_id = "ses_secret";
    let mut state = create_session_state(CreateSessionStateInput {
        thread_id: thread_id.into(),
        open_code_session_id: session_id.into(),
        directory: "/repo".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        context_max_tokens: None,
    });
    state.active_turn_id = Some("turn-1".into());
    let counter = Cell::new(0);
    let context = NormalizeContext {
        event_id: Rc::new(move || {
            counter.set(counter.get() + 1);
            format!("oc-{}", counter.get())
        }),
        now_iso: Rc::new(|| AT.into()),
    };
    let running = json!({ "status": "running", "input": args(), "title": "request_secret", "time": { "start": 1 } });
    let completed = json!({
        "status": "completed", "input": args(),
        // OpenCode keeps the MCP result's text as the output the model reads.
        "output": result_text(result), "metadata": { "truncated": false }, "title": "request_secret", "time": { "start": 1, "end": 2 },
    });
    let mut events = vec![];
    for (status, tool_state) in [("running", running), ("completed", completed)] {
        let part = json!({
            "id": "prt_secret", "sessionID": session_id, "messageID": "msg_secret", "type": "tool",
            "tool": "orquester-0123456789abcdef_request_secret", "callID": "call_secret", "state": tool_state,
        });
        let frame = json!({ "id": format!("evt_{status}"), "type": "message.part.updated", "properties": { "sessionID": session_id, "part": part } });
        let raw = as_raw_event(&frame).expect("a frame");
        events.extend(normalize_open_code_event(&mut state, &raw, &context).events);
    }
    events
}

// The host: real ingestion → orchestrator → real store + real index

fn files_under(dir: &str) -> Vec<String> {
    let mut out = vec![];
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = std::fs::metadata(&path).unwrap();
        let path = path.to_str().unwrap().to_owned();
        if kind.is_dir() {
            out.extend(files_under(&path));
        } else if kind.is_file() {
            out.push(path);
        }
    }
    out
}
fn file_holds(path: &str, text: &str) -> bool {
    std::fs::read(path).unwrap().windows(text.len()).any(|window| window == text.as_bytes())
}

/// The ingestion's warnings, as JSON.
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl IngestionLogger for Warnings {
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(format!("{message} {}", detail.map(|detail| detail.text()).unwrap_or_default()));
    }
}

struct Pipeline {
    store: Rc<dyn AgentThreadStore>,
    index: Rc<dyn ThreadIndex>,
    host: TestHost<dyn AgentThreadStore>,
    redactor: Rc<SessionSecretRedactor>,
    ingestion: Rc<dyn Ingestion>,
    warnings: Rc<Warnings>,
    logs: [Rc<RecordingLogger>; 2],
    root: TempDir,
}
fn pipeline() -> Pipeline {
    let root = temp_dir("orq-secret-redaction-");
    let store = create_thread_store(ThreadStoreOptions { root_dir: root.join("threads"), ..Default::default() });
    let index_logger = create_recording_logger();
    let index = create_thread_index(ThreadIndexOptions { file_path: root.join("index.sqlite"), logger: index_logger.clone(), clock: None });
    assert!(index.available());
    let host = create_test_host_on(store.clone(), TestHostOptions { index: Some(index.clone()), ..Default::default() });
    let redactor = Rc::new(SessionSecretRedactor::new());
    let warnings = Rc::new(Warnings::default());
    let orchestrator = host.orchestrator.clone();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        session_tool_names: Some(known_session_tool_names(None)),
        secrets: Some(redactor.clone()),
        logger: Some(warnings.clone()),
        ..IngestionOptions::new(Rc::new(move |id, events| Box::pin(orchestrator.ingestion_sink(id, events))), Rc::new(RecordingLiveness))
    });
    let logs = [host.logger.clone(), index_logger];
    Pipeline { store, index, host, redactor, ingestion, warnings, logs, root }
}
impl Pipeline {
    async fn thread(&self, id: &str) -> String {
        self.host.create_thread(TestThreadInput { thread_id: Some(id.into()), ..Default::default() }).await.unwrap()
    }
    async fn ingest(&self, events: impl IntoIterator<Item = RuntimeEvent>) {
        for event in events {
            self.ingestion.ingest(Rc::new(event)).await.unwrap();
        }
        self.ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
        self.host.settle().await.unwrap();
    }
    async fn snapshot(&self, thread_id: &str) -> Rc<ThreadSnapshotPayload> {
        let ThreadReadResponse::Snapshot { thread } = self.host.orchestrator.read_thread(thread_id, None, Default::default()).await.unwrap() else {
            panic!("not a snapshot")
        };
        thread
    }
    /// TS's `t.after`.
    async fn stop(self) {
        self.host.stop().await.unwrap();
        self.index.stop().await;
        self.store.close();
    }
}

// request_secret: the value reaches the call and nothing the host keeps

type EventsOf = fn(&str, &CallToolResult) -> Vec<RuntimeEvent>;

/// One provider's report of an answered `request_secret`. `live`: the host remembers the value; or it restarted, and has the shape alone.
async fn the_value_reaches_the_call_and_nothing_the_host_keeps(provider: &str, events_of: EventsOf, live: bool) {
    let p = pipeline();
    let thread_id = p.thread(&format!("{provider}-{}", if live { "live" } else { "restart" })).await;

    let result = answered_call(&thread_id, &p.redactor, live).await;
    // Delivered: the call that asked gets the value, once.
    assert_eq!(to_value(&result)["structuredContent"]["value"], VALUE);
    assert!(result_text(&result).contains(VALUE));

    let events = events_of(&thread_id, &result);
    let completed = events.iter().find(|event| event.body.event_type().as_str() == "item.completed");
    let completed_item = completed.unwrap_or_else(|| panic!("{provider}'s normaliser completed the call")).item_id.clone().unwrap();
    assert!(stringify(&events).contains(VALUE), "the provider's report carries the value");

    // The provider's raw frames, as `raw.ndjson` gets them.
    let frame = json!({ "reported": to_value(&events), "result": to_value(&result) });
    p.store.log_raw_frame(&thread_id, &p.redactor.redact_frame(&thread_id, &frame));

    p.ingest(events).await;
    p.index.drain().await;

    // Every read the host serves.
    let orchestrator = &p.host.orchestrator;
    let snapshot = p.snapshot(&thread_id).await;
    assert!(!stringify(&*snapshot).contains(VALUE), "snapshot");
    let items: Vec<Value> = snapshot.items.iter().map(to_value).collect();
    let is_the_call = |item: &&Value| {
        let payload = &item["payload"];
        item["kind"] == "activity" && payload["toolUseId"] == completed_item.as_str() && payload["itemType"] == "mcp_tool_call"
    };
    let wire = items.iter().rev().find(is_the_call).expect("the call's row is in the snapshot");
    let wire_id = wire["id"].as_str().unwrap();
    let row = orchestrator.read_item(&thread_id, wire_id).await.unwrap().expect("the full item reads back");
    assert!(!stringify(&row).contains(VALUE), "full item read");
    assert!(!stringify(&orchestrator.read_tool_output(&thread_id, wire_id).await.unwrap()).contains(VALUE), "tool output");
    let query = ThreadSearchQuery { q: VALUE.into(), limit: Some(5), project_path: None };
    assert_eq!(orchestrator.search_threads(query).hits, [], "search");
    for logger in &p.logs {
        for entry in logger.entries.borrow().iter() {
            assert!(!entry.message.contains(VALUE) && !stringify(&entry.detail).contains(VALUE), "host log");
        }
    }
    assert!(!p.warnings.0.borrow().iter().any(|line| line.contains(VALUE)), "ingestion warnings");

    // Every file under the store's root (events.ndjson, state.json, raw.ndjson) and the index.
    p.store.close();
    p.index.stop().await;
    let mut files = files_under(&p.root.join("threads"));
    files.extend(files_under(p.root.path()).into_iter().filter(|file| file.contains("index.sqlite")));
    assert!(files.iter().any(|file| file.ends_with("events.ndjson")));
    assert!(files.iter().any(|file| file.ends_with("raw.ndjson")));
    for file in &files {
        assert!(!file_holds(file, VALUE), "{file} holds the value");
    }

    // What the row keeps: the request and its outcome, the card's record.
    let references = &wire["payload"]["data"]["sessionTool"];
    assert_eq!(references["name"], "request_secret");
    assert_eq!(references["references"]["secretRequest"], json!({ "name": "DEPLOY_KEY", "purpose": "Push the release", "outcome": "provided" }));
    p.stop().await;
}

/// request_secret — the value reaches the call and nothing the host keeps > claude, live (the host remembers the value)
#[rt::test]
async fn claude_live_the_host_remembers_the_value() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("claude", claude_events, true).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > claude, after a host restart (shape alone)
#[rt::test]
async fn claude_after_a_host_restart_shape_alone() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("claude", claude_events, false).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > codex, live (the host remembers the value)
#[rt::test]
async fn codex_live_the_host_remembers_the_value() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("codex", codex_events, true).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > codex, after a host restart (shape alone)
#[rt::test]
async fn codex_after_a_host_restart_shape_alone() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("codex", codex_events, false).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > grok, live (the host remembers the value)
#[rt::test]
async fn grok_live_the_host_remembers_the_value() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("grok", grok_events, true).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > grok, after a host restart (shape alone)
#[rt::test]
async fn grok_after_a_host_restart_shape_alone() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("grok", grok_events, false).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > opencode, live (the host remembers the value)
#[rt::test]
async fn opencode_live_the_host_remembers_the_value() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("opencode", open_code_events, true).await;
}
/// request_secret — the value reaches the call and nothing the host keeps > opencode, after a host restart (shape alone)
#[rt::test]
async fn opencode_after_a_host_restart_shape_alone() {
    the_value_reaches_the_call_and_nothing_the_host_keeps("opencode", open_code_events, false).await;
}

/// A finished command whose line and output carry the value.
fn curl_command() -> Value {
    let command = format!("curl -H \"Authorization: Token {VALUE}\" https://example.test");
    json!({
        "itemType": "command_execution", "status": "completed", "title": "curl",
        "data": { "command": command, "output": format!("token={VALUE}\n") },
    })
}

/// request_secret — the value reaches the call and nothing the host keeps > a value the agent repeats later is masked too — while the host remembers it
#[rt::test]
async fn a_value_the_agent_repeats_later_is_masked_too_while_the_host_remembers_it() {
    let p = pipeline();
    let thread_id = p.thread("echo").await;
    answered_call(&thread_id, &p.redactor, true).await;
    let echoed = json!({
        "eventId": "cmd-1", "threadId": thread_id, "createdAt": AT, "type": "item.completed", "itemId": "cmd-1", "payload": curl_command(),
    });
    p.ingest([runtime_event(echoed)]).await;
    let text = stringify(&p.host.orchestrator.read_item(&thread_id, "cmd-1").await.unwrap());
    assert!(!text.contains(VALUE));
    assert!(text.contains(SECRET_REDACTED_TEXT));
    p.stop().await;
}

/// secrets × the other agent-visuals tasks > the secret is masked BEFORE a session tool's result is bounded: a cut never keeps part of a value
#[rt::test]
async fn the_secret_is_masked_before_a_session_tools_result_is_bounded_a_cut_never_keeps_part_of_a_value() {
    let p = pipeline();
    let thread_id = p.thread("bounded").await;
    p.redactor.remember(&thread_id, &[VALUE.to_owned()]);
    // A session tool's result string past the 64 KiB cut, the value straddling the cut. (Words, not one long run: a base64-looking run would be
    // dropped whole.)
    let text = format!("{}{VALUE} and more", &"lorem ipsum ".repeat(6000)[..64 * 1024 - 20]);
    let item = json!({
        "type": "mcpToolCall", "id": "call_big", "server": "orquester", "tool": "html_preview", "status": "completed",
        "arguments": { "html": "<p>x</p>" }, "appContext": null,
        "result": { "content": [{ "type": "text", "text": text }], "structuredContent": null, "_meta": null },
        "error": null, "durationMs": 5, "readOnlyHint": true,
    });
    let event = json!({
        "eventId": "call_big", "threadId": thread_id, "createdAt": AT, "type": "item.completed", "itemId": "call_big", "turnId": "turn-1",
        "payload": classified(&classify_item(&item, None)),
    });
    p.ingest([runtime_event(event)]).await;
    let snapshot = p.snapshot(&thread_id).await;
    let of_the_call = |entry: &&ThreadItem| entry.kind() == "activity" && to_value(entry)["payload"]["toolUseId"] == "call_big";
    let wire = snapshot.items.iter().find(of_the_call).expect("the call's row is in the snapshot");
    let row = stringify(&p.host.orchestrator.read_item(&thread_id, wire.id()).await.unwrap());
    assert!(row.contains("\"html_preview\"") && row.contains("lorem ipsum"), "the row was written");
    assert!(!row.contains(&VALUE[..16]), "no part of the value survives the cut");
    for file in files_under(p.root.path()) {
        assert!(!file_holds(&file, &VALUE[..16]), "{file}");
    }
    p.stop().await;
}

/// secrets × the other agent-visuals tasks > a fork's child: the parent's turns its replay carries over are stored masked, the child given nothing
#[rt::test]
async fn a_forks_child_the_parents_turns_its_replay_carries_over_are_stored_masked_the_child_given_nothing() {
    let p = pipeline();
    let parent = p.thread("parent").await;
    let child = p.thread("child").await;
    p.redactor.remember(&parent, &[VALUE.to_owned()]);
    p.redactor.link(&child, &parent);
    p.ingest([runtime_event(json!({
        "eventId": "replay-1", "threadId": child, "createdAt": AT, "type": "item.completed", "itemId": "cmd-1", "turnId": "turn-1",
        "raw": { "source": HISTORICAL_RAW_SOURCE, "method": "history", "payload": {} }, "payload": curl_command(),
    }))])
    .await;
    assert!(!stringify(&*p.snapshot(&child).await).contains(VALUE));
    for file in files_under(&p.root.join("threads")) {
        assert!(!file_holds(&file, VALUE), "{file}");
    }
    p.stop().await;
}

// The redactor

fn event(thread_id: &str, item_type: &str, data: Value) -> Rc<RuntimeEvent> {
    Rc::new(runtime_event(json!({
        "eventId": "e", "threadId": thread_id, "createdAt": AT, "type": "item.completed", "itemId": "i",
        "payload": { "itemType": item_type, "status": "completed", "data": data },
    })))
}
/// A redactor whose thread `thread_id` holds these values.
fn holding(thread_id: &str, values: &[&str]) -> SessionSecretRedactor {
    let redactor = SessionSecretRedactor::new();
    redactor.remember(thread_id, &values.iter().map(|value| value.to_string()).collect::<Vec<_>>());
    redactor
}
fn data_of(event: &RuntimeEvent) -> Value {
    to_value(event)["payload"]["data"].clone()
}
/// The value, 100 objects down.
fn deep() -> Value {
    (0..100).fold(json!({ "leaf": VALUE }), |inner, _| json!({ "inner": inner }))
}

/// the redactor > masks a thread's values in that thread only, and returns untouched events as they were
#[rt::test]
async fn masks_a_threads_values_in_that_thread_only_and_returns_untouched_events_as_they_were() {
    let redactor = holding("a", &[VALUE]);
    let leaked = event("a", "command_execution", json!({ "output": format!("x{VALUE}y"), "nested": [VALUE] }));
    let masked = json!({ "output": format!("x{SECRET_REDACTED_TEXT}y"), "nested": [SECRET_REDACTED_TEXT] });
    assert_eq!(data_of(&redactor.redact_event(leaked.clone())), masked);
    assert!(stringify(&*leaked).contains(VALUE), "the input is not mutated");
    let other = event("b", "command_execution", json!({ "output": VALUE }));
    assert!(Rc::ptr_eq(&redactor.redact_event(other.clone()), &other), "another thread's events are not touched");
    let clean = event("a", "command_execution", json!({ "output": "nothing here" }));
    assert!(Rc::ptr_eq(&redactor.redact_event(clean.clone()), &clean));
}

/// the redactor > by-value masking outside MCP rows is for distinctive values only; MCP rows mask any value
#[rt::test]
async fn by_value_masking_outside_mcp_rows_is_for_distinctive_values_only_mcp_rows_mask_any_value() {
    assert!(is_distinctive_secret("hunter22"), "8 characters, two classes");
    assert!(!is_distinctive_secret("password"), "a plain word");
    assert!(is_distinctive_secret("abcdefghijklmnop"), "16 characters of any kind");
    assert!(!is_distinctive_secret("Ab1!"), "too short");
    let redactor = holding("a", &["password", "1234"]);
    let command = event("a", "command_execution", json!({ "output": "enter password 1234" }));
    assert!(Rc::ptr_eq(&redactor.redact_event(command.clone()), &command), "plain words would shred the transcript");
    let masked = stringify(&*redactor.redact_event(event("a", "mcp_tool_call", json!({ "result": "password 1234" }))));
    assert!(!masked.contains("password") && !masked.contains("1234"));
    // Raw frames: only distinctive values by value; the shape strip still applies.
    let line = json!({ "line": "password 1234" });
    assert_eq!(*redactor.redact_frame("a", &line), line);
    let result = json!({ "secretRequest": { "name": "PIN", "outcome": "provided" }, "value": "1234" });
    assert!(!stringify(&*redactor.redact_frame("a", &json!({ "text": stringify(&result) }))).contains("1234"));
}

/// the redactor > a value that occurs in an event's own ids and time stays there
#[rt::test]
async fn a_value_that_occurs_in_an_events_own_ids_and_time_stays_there() {
    let row = |pin: &str| {
        json!({
            "eventId": "evt-2026", "threadId": "thread-7", "createdAt": "2026-10-14T10:00:00.000Z", "type": "item.completed", "itemId": "call-1",
            "raw": { "source": "acp.jsonrpc", "payload": { "pin": pin } },
            "payload": { "itemType": "web_search", "agentId": "call-0", "data": { "vendorTool": "use_tool", "pin": pin } },
        })
    };
    let redactor = holding("thread-7", &["2026", "call", "thread"]);
    assert_eq!(to_value(&*redactor.redact_event(Rc::new(runtime_event(row("2026"))))), row(SECRET_REDACTED_TEXT));
}

/// the redactor > a value that spells a protocol literal does not cost the event
#[rt::test]
async fn a_value_that_spells_a_protocol_literal_does_not_cost_the_event() {
    let redactor = holding("a", &["completed", "tool"]);
    let masked = to_value(&*redactor.redact_event(event("a", "mcp_tool_call", json!({ "result": "it completed" }))));
    assert_eq!(masked["type"], "item.completed");
    let data = json!({ "result": format!("it {SECRET_REDACTED_TEXT}") });
    assert_eq!(masked["payload"], json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data }));
}

/// the redactor > fails closed: an MCP row or a raw frame too deep to check is not kept
#[rt::test]
async fn fails_closed_an_mcp_row_or_a_raw_frame_too_deep_to_check_is_not_kept() {
    let redactor = holding("a", &[VALUE]);
    assert_eq!(data_of(&redactor.redact_event(event("a", "mcp_tool_call", deep()))), SECRET_REDACTED_TEXT);
    assert_eq!(*redactor.redact_frame("a", &deep()), SECRET_REDACTED_TEXT);
    // Without a value to look for, the shape strip still refuses to pass an unwalked tail through.
    assert!(!stringify(&*SessionSecretRedactor::new().redact_frame("b", &deep())).contains(VALUE));
}

/// the redactor > a pasted value's stray spaces: the trimmed value is masked too
#[rt::test]
async fn a_pasted_values_stray_spaces_the_trimmed_value_is_masked_too() {
    let redactor = holding("a", &[&format!("  {VALUE}\t")]);
    let echoed = event("a", "command_execution", json!({ "output": format!("export K={VALUE}") }));
    assert!(!stringify(&*redactor.redact_event(echoed)).contains(VALUE));
}

/// the redactor > fails closed for any event of a thread holding a value when it is too deep to check
#[rt::test]
async fn fails_closed_for_any_event_of_a_thread_holding_a_value_when_it_is_too_deep_to_check() {
    let command = to_value(&*holding("a", &[VALUE]).redact_event(event("a", "command_execution", deep())));
    assert_eq!(command["payload"]["itemType"], "command_execution", "identity kept");
    assert_eq!(command["payload"]["data"], SECRET_REDACTED_TEXT, "nothing nested kept");
    assert!(!stringify(&command).contains(VALUE));
}

/// the redactor > a raw frame loses a request_secret result's value by shape alone
#[rt::test]
async fn a_raw_frame_loses_a_request_secret_results_value_by_shape_alone() {
    let content = json!({ "secretRequest": { "name": "K", "outcome": "provided" }, "value": VALUE });
    let frame = json!({ "method": "item/completed", "params": { "item": { "result": { "structuredContent": content } } } });
    assert!(!stringify(&*SessionSecretRedactor::new().redact_frame("a", &frame)).contains(VALUE));
}

/// the redactor > a fork's child is masked with its parent's values, read live — never given them
#[rt::test]
async fn a_forks_child_is_masked_with_its_parents_values_read_live_never_given_them() {
    let redactor = holding("parent", &[VALUE]);
    redactor.link("child", "parent");
    redactor.link("grandchild", "child");
    let said = |thread_id: &str, text: &str| event(thread_id, "assistant_message", json!({ "text": text }));
    for thread_id in ["child", "grandchild"] {
        let replayed = said(thread_id, &format!("the key is {VALUE}"));
        assert!(!stringify(&*redactor.redact_event(replayed)).contains(VALUE), "{thread_id}");
    }
    // A sibling, and a link onto itself, change nothing.
    let sibling = said("other", VALUE);
    assert!(Rc::ptr_eq(&redactor.redact_event(sibling.clone()), &sibling));
    redactor.link("parent", "parent");
    redactor.link("parent", "grandchild"); // a cycle: the walk still ends
    assert!(!stringify(&*redactor.redact_event(said("parent", VALUE))).contains(VALUE));
    // A forgotten child loses its link with the rest.
    redactor.forget("child");
    let after = said("child", VALUE);
    assert!(Rc::ptr_eq(&redactor.redact_event(after.clone()), &after));
}

/// the redactor > an MCP App's call through Grok's use_tool is an MCP row: any value masked; its snapshot and proxied answers too
#[rt::test]
async fn an_mcp_apps_call_through_groks_use_tool_is_an_mcp_row_any_value_masked_its_snapshot_and_proxied_answers_too() {
    let redactor = holding("a", &["1234"]);
    redactor.remember("a", &[VALUE.to_owned()]);
    let output = json!({ "OkayOutput": format!("pin 1234 {VALUE}") });
    let grok_app = json!({
        "vendorTool": "use_tool",
        "rawInput": { "variant": "UseTool", "tool_name": "apps__show_widget", "tool_input": { "pin": "1234" } },
        "rawOutput": { "type": "MCP", "server_name": "apps", "tool_name": "show_widget", "output": output },
    });
    let masked = stringify(&*redactor.redact_event(event("a", "dynamic_tool_call", grok_app)));
    assert!(!masked.contains("1234") && !masked.contains(VALUE));
    // The snapshot document: distinctive values only, as a raw frame.
    assert_eq!(redactor.mask_text("a", &format!("<p>{VALUE}</p><p>1234</p>")), format!("<p>{SECRET_REDACTED_TEXT}</p><p>1234</p>"));
    // A proxied answer bound for the app: as an MCP row.
    let answer = |text: &str| json!({ "content": [{ "type": "text", "text": text }] });
    assert_eq!(redactor.mask_value("a", answer("pin 1234")), answer(&format!("pin {SECRET_REDACTED_TEXT}")));
    assert_eq!(redactor.mask_value("b", answer("pin 1234")), answer("pin 1234"));
}

/// the redactor > forgets a released thread's values
#[rt::test]
async fn forgets_a_released_threads_values() {
    let p = pipeline();
    p.redactor.remember("gone", &[VALUE.to_owned()]);
    assert_eq!(p.redactor.mask_text("gone", VALUE), SECRET_REDACTED_TEXT);
    p.ingestion.forget("gone").await.unwrap();
    assert_eq!(p.redactor.mask_text("gone", VALUE), VALUE);
    p.stop().await;
}

/// the host's teardown > persists a held stream tail before the host stops; an ordinary drain leaves it held
#[rt::test]
async fn persists_a_held_stream_tail_before_the_host_stops_an_ordinary_drain_leaves_it_held() {
    let p = pipeline();
    let thread_id = p.host.create_thread(Default::default()).await.unwrap();
    p.redactor.remember(&thread_id, &[VALUE.to_owned()]);
    let draining = p.ingestion.clone();
    p.host.ingestion.drain.set(Rc::new(move |options| draining.drain(options)));
    let tail = json!({
        "eventId": "tail-1", "threadId": thread_id, "createdAt": AT, "type": "content.delta", "itemId": "call-tail", "turnId": "turn-1",
        "payload": { "streamKind": "command_output", "delta": "end correct-" },
    });
    p.ingestion.ingest(Rc::new(runtime_event(tail))).await.unwrap();
    let output = async || {
        let written = activities(&p.store.read_all(&thread_id).await.unwrap().events);
        let deltas = written.iter().filter(|activity| activity.activity_kind == "tool.output");
        deltas.map(|activity| to_value(&activity.payload)["delta"].as_str().unwrap().to_owned()).collect::<String>()
    };
    p.host.orchestrator.drain().await.unwrap();
    assert_eq!(output().await, "end ");
    p.host.stop().await.unwrap();
    assert_eq!(output().await, "end correct-", "the durable log keeps the tail when no more chunks can arrive");
    p.stop().await;
}
