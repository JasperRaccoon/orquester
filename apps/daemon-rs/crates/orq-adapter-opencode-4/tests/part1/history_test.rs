//! Port of apps/daemon/src/agent-host/adapters/opencode/history.test.ts
//!
//! Replay tests for the E6 history projection: a committed `GET /session/:id/message` body, read through the thread session and
//! `project_open_code_history`, asserting the `RuntimeEvent` sequence a resumed thread would render (spec §4.1, §9).
//!
//! Fixture 10 is the primary source because it captures the whole shape the projection cares about in one file: a prompt, its answer, a trailing
//! unanswered prompt, the fork of that history under **new** ids, and an empty fork. Fixtures 3 and 6 add the two part kinds fixture 10 has no
//! example of: a completed tool call (and a prompt answered by two assistant messages) and an aborted one with reasoning.
//!
//! Nothing here is hand-written: every message body is read out of the capture.
use crate::{of_type, read, read_fixture, rows, types};
use orq_adapter_opencode_1::agent_host::adapters::opencode::history::{ProjectHistoryContext, project_open_code_history};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeClientOptions};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::OpenCodeServerHandle;
use orq_adapter_opencode_4::agent_host::adapters::opencode::session::{
    OpenCodeStopInput, OpenCodeThreadSession, OpenCodeThreadSessionDeps, StartOpenCodeSessionInput,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, Clock, IdGen, LogDetail};
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{HISTORICAL_RAW_SOURCE, ModelSelection, RuntimeEvent, RuntimeMode};
use rt::abort::AbortController;
use rt::date::Date;
use rt::fetch::{BodyInit, ReadableStream, RequestInit, Response, ResponseInit, UnderlyingSource, fetch_fn};
use rt::{Deferred, Result};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

const NOW: &str = "2026-09-21T00:00:00.000Z";

/// The last `GET /session/<id>/message` body in a capture: the exact payload `read_thread` would have received.
fn history_for(fixture: &str, session_id: &str) -> Vec<Value> {
    let path = format!("/session/{session_id}/message");
    let records = read_fixture(fixture);
    let found = records.iter().rev().find(|record| {
        record.is_http("GET", |at| at == path || at.starts_with(&format!("{path}?"))) && record.data["responseBody"].is_array()
    });
    let found = found.unwrap_or_else(|| panic!("{fixture} has no GET {path}"));
    found.data["responseBody"].as_array().unwrap().clone()
}

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}
struct Still;
impl Clock for Still {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        NOW.to_owned()
    }
}
struct Fixed;
impl IdGen for Fixed {
    fn event_id(&self) -> String {
        "event".to_owned()
    }
    fn message_id(&self, _: &str) -> String {
        "message".to_owned()
    }
    fn uuid(&self) -> String {
        "id".to_owned()
    }
}

fn answer(body: &Value) -> Response {
    let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    Response::new(rt::json::stringify(body), ResponseInit { status: 200, headers: headers.into(), ..Default::default() }).unwrap()
}

/// What the server says: an event stream that stays open until it is aborted, and `messages` for every history.
fn serve(url: &str, init: &RequestInit, messages: &Value) -> Result<Response> {
    let url = rt::url::Url::parse(url)?;
    Ok(match url.pathname() {
        "/event" => {
            let (stream, controller) = ReadableStream::with_controller(UnderlyingSource::new());
            if let Some(signal) = &init.signal {
                signal.on_abort(move |_| {
                    let _ = controller.close();
                });
            }
            let headers = vec![("content-type".to_owned(), "text/event-stream".to_owned())];
            Response::new(BodyInit::from(stream), ResponseInit { status: 200, headers: headers.into(), ..Default::default() })?
        }
        path if path.ends_with("/message") => answer(messages),
        "/session" | "/session/ses_history" => answer(&json!({ "id": "ses_history", "directory": "/repo" })),
        "/session/status" => answer(&json!({})),
        _ => answer(&json!([])),
    })
}

/// Captured HTTP bytes enter through the same read interface as a resumed thread.
async fn project(thread_id: &str, messages: Vec<Value>) -> Vec<RuntimeEvent> {
    let abort = AbortController::new();
    let unused = || "/unused".to_owned();
    let ctx = AdapterContext {
        logger: Rc::new(Quiet),
        clock: Rc::new(Still),
        ids: Rc::new(Fixed),
        resolve_attachment_path: Rc::new(move |_, _| Box::pin(async move { Ok(unused()) })),
        attachments_dir: Rc::new(move |_| unused()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(|_| Ok(Default::default())),
        resolve_bin: Rc::new(move |_| Box::pin(async move { Ok(Some(unused())) })),
        session_path: Rc::new(unused),
        tmp_dir: Rc::new(unused),
        leftover_work_path: None,
        signal: abort.signal(),
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    };
    let messages = Rc::new(Value::from(messages));
    let exited = Deferred::new();
    let server = Rc::new(OpenCodeServerHandle {
        url: "http://opencode.test".to_owned(),
        version: "1.18.32".to_owned(),
        project_dir: "/repo".to_owned(),
        pool_key: "global".to_owned(),
        pid: None,
        context_maximums: Rc::default(),
        client: Rc::new(move |directory, _| {
            let messages = messages.clone();
            OpenCodeClient::new(OpenCodeClientOptions {
                base_url: "http://opencode.test".to_owned(),
                directory: directory.to_owned(),
                fetch_impl: Some(fetch_fn(move |url, init| {
                    let messages = messages.clone();
                    async move { serve(&url, &init, &messages) }
                })),
                ..Default::default()
            })
        }),
        exited: exited.promise(),
        has_exited: Rc::new(|| false),
        release: Rc::new(|| {}),
    });
    let deps = OpenCodeThreadSessionDeps { ctx, emit: Rc::new(|_| {}), on_closed: Rc::new(|_| {}) };
    let model = ModelSelection { model: "provider/model".to_owned(), ..Default::default() };
    let input = StartOpenCodeSessionInput::new(thread_id, "/repo", model, RuntimeMode::ApprovalRequired, server);
    let session = OpenCodeThreadSession::start(deps, input).await.unwrap();
    let snapshot = session.read_thread().await;
    session.stop(OpenCodeStopInput::new("test", true)).await;
    abort.abort();
    let counter = Cell::new(0);
    let ctx = ProjectHistoryContext {
        event_id: Rc::new(move || {
            counter.set(counter.get() + 1);
            format!("evt-{}", counter.get())
        }),
        now_iso: Rc::new(|| NOW.to_owned()),
    };
    project_open_code_history(&snapshot.unwrap(), &ctx)
}

fn items_of(events: &[RuntimeEvent]) -> Vec<Value> {
    of_type(events, "item.completed")
}

/// What each item is and says.
fn said(events: &[RuntimeEvent]) -> Value {
    rows(&items_of(events), &["payload.itemType", "payload.detail"])
}

/// The first text part of a message.
fn text_part(message: &mut Value) -> &mut Value {
    message["parts"].as_array_mut().unwrap().iter_mut().find(|part| part["type"] == "text").expect("the message has a text part")
}

const FIXTURE_10: &str = "10-fork-rollback-and-messages.ndjson";
const ROOT_SESSION: &str = "ses_f3e57df42ffeYDUh6RvaJqgKpe";
const EMPTY_FORK: &str = "ses_f3e57c504ffe3tko2eNnLjl5PB";

/// fixture 10: history preserves messages, settled turns, unavailable usage and historical attribution
#[rt::test]
async fn fixture_10_history_preserves_messages_turns_and_attribution() {
    let events = project("thread-1", history_for(FIXTURE_10, ROOT_SESSION)).await;

    // Two turns: the answered prompt, then the trailing prompt nothing answered.
    assert_eq!(
        types(&events),
        ["turn.started", "item.completed", "item.completed", "turn.completed", "turn.started", "item.completed", "turn.completed"]
    );
    assert_eq!(
        said(&events),
        json!([
            ["user_message", "Say the single word: alpha."],
            ["assistant_message", "alpha"],
            // The trailing prompt is a turn of its own, or resuming would silently lose the last thing the user said.
            ["user_message", "Say the single word: bravo."]
        ])
    );
    assert!(items_of(&events).iter().all(|item| item["payload"]["status"] == "completed"));
    let completions = of_type(&events, "turn.completed");
    assert_eq!(completions.len(), 2);
    for completed in &completions {
        // History is over: `interrupted` would colour a settled row red for nothing.
        assert_eq!(completed["payload"]["state"], "completed");
        assert_eq!(completed["payload"]["tokenUsage"]["usageStatus"], "unavailable");
    }
    for event in events.iter().map(rt::json::to_value) {
        // The host tests this exact literal to keep history out of attention, pushes and live turns, so it must be the shared constant.
        assert_eq!(event["raw"]["source"], HISTORICAL_RAW_SOURCE);
        assert_eq!(event["threadId"], "thread-1");
        assert!(event["turnId"].is_string());
        assert_eq!(event["providerRefs"]["providerTurnId"], event["turnId"]);
        assert!(event["createdAt"].is_string());
    }
    // The turn is keyed on the ASSISTANT message, the unit `rollback_thread` counts.
    assert_eq!(events[0].turn_id.as_deref(), Some("msg_0c1a825550011EKYcpxIULTkGe"));
}

/// fixture 10: an empty fork projects to no events at all
#[rt::test]
async fn fixture_10_empty_fork_projects_to_nothing() {
    assert_eq!(project("thread-1", history_for(FIXTURE_10, EMPTY_FORK)).await, []);
}

/// fixture 10: a replayed prompt loses the `Attached files:` block the adapter appended
#[rt::test]
async fn fixture_10_replayed_prompt_loses_the_attached_files_block() {
    // The capture's own bodies, carrying the text the adapter SENDS with a non-native attachment (`attachment_lines.rs`): OpenCode stores a
    // prompt's text part as it was sent, suffix included.
    let mut messages = history_for(FIXTURE_10, ROOT_SESSION);
    let mut set_text = |index: usize, text: &str| text_part(&mut messages[index])["text"] = text.into();
    set_text(0, "hello\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx");
    // The agent's text was never the adapter's, so a block it wrote stays.
    set_text(1, "done\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx");
    // An attachment-only prompt: the block is all the user sent, and a replay has no attachment chips to show instead, so it stays.
    set_text(2, "Attached files:\n- notes.txt: /a/notes.txt");

    assert_eq!(
        said(&project("thread-1", messages).await),
        json!([
            ["user_message", "hello"],
            ["assistant_message", "done\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx"],
            ["user_message", "Attached files:\n- notes.txt: /a/notes.txt"]
        ])
    );
}

/// fixture 10: a synthetic user text part replays as nothing, never as the user's words
#[rt::test]
async fn fixture_10_synthetic_user_text_replays_as_nothing() {
    // 1.18.32 prompts a background `task` call's session with the child's answer (`TaskTool.injectBackgroundResult`, read from the source, not
    // captured): a user message whose one text part is `synthetic`, here the capture's first prompt, rewritten that way. Live, no user text part
    // is ever a row.
    let mut messages = history_for(FIXTURE_10, ROOT_SESSION);
    let envelope = [
        "<task id=\"ses_child\" state=\"completed\">",
        "<summary>Background task completed: list files</summary>",
        "<task_result>",
        "Found README.md and a.ts.",
        "</task_result>",
        "</task>",
    ]
    .join("\n");
    let injected = text_part(&mut messages[0]);
    injected["text"] = envelope.into();
    injected["synthetic"] = true.into();
    // A prompt that carries the user's own text beside server-written text keeps only the user's.
    let trailing = messages[2]["parts"].as_array_mut().unwrap();
    let mut written = trailing[0].clone();
    written["id"] = "prt_server_written".into();
    written["text"] = "written by the server".into();
    written["synthetic"] = true.into();
    trailing.push(written);

    let events = project("thread-1", messages).await;
    // The injected prompt's turn keeps the parent's reply to it, and no "You".
    assert_eq!(said(&events), json!([["assistant_message", "alpha"], ["user_message", "Say the single word: bravo."]]));
    assert!(
        !types(&events).iter().any(|kind| kind.starts_with("task.")),
        "history replays no roster rows: the child's run and its result are the live path's"
    );
}

/// fixture 3: a completed tool call replays under its lifecycle type with its callID
#[rt::test]
async fn fixture_3_completed_tool_call_replays_under_its_lifecycle_type() {
    let messages = history_for("03-permission-ask-reply-once.ndjson", "ses_f3e621707ffej6ZWX9gnB3hIjM");
    let items = items_of(&project("thread-1", messages).await);

    let tool = items.iter().find(|item| item["payload"]["itemType"] == "command_execution");
    let tool = tool.expect("the bash call should replay as a command_execution item");
    assert_eq!(tool["payload"]["status"], "completed");
    assert_eq!(tool["payload"]["title"], "echo hi");
    assert_eq!(tool["payload"]["detail"], "hi\n");
    // §5.1: the stable handle across a call's lifecycle.
    assert_eq!(tool["payload"]["data"]["toolUseId"], "tool_bash_hUFbWmc0v5dvHJZ6lgfR");
    assert_eq!(tool["itemId"], "tool_bash_hUFbWmc0v5dvHJZ6lgfR");
    assert_eq!(tool["payload"]["data"]["command"], "echo hi");

    // Two assistant messages answer ONE prompt here, so the prompt must be attached to the first of them only, never replayed twice.
    assert_eq!(items.iter().filter(|item| item["payload"]["itemType"] == "user_message").count(), 1);
}

/// fixture 6: reasoning replays as its own item and an aborted tool call is failed
#[rt::test]
async fn fixture_6_reasoning_replays_and_an_aborted_tool_call_is_failed() {
    let messages = history_for("06-abort-with-permission-pending.ndjson", "ses_f3e59fb7affeW8iTraEqOrrRL6");
    let events = project("thread-1", messages).await;
    let items = items_of(&events);

    let reasoning = items.iter().find(|item| item["payload"]["itemType"] == "reasoning").unwrap();
    assert!(read(reasoning, "payload.detail").as_str().unwrap().contains("Executing Bash Command"));

    let tool = items.iter().find(|item| item["payload"]["itemType"] == "command_execution").unwrap();
    assert_eq!(tool["payload"]["status"], "failed");
    assert_eq!(tool["payload"]["detail"], "Tool execution aborted");

    // No approval is replayed: an answered-or-abandoned request is not actionable.
    let types = types(&events);
    assert!(!types.iter().any(|kind| kind == "request.opened"));
    assert!(!types.iter().any(|kind| kind == "content.delta"));
}

/// fixture 10: the per-turn system addendum — session-tool instructions included — never replays
#[rt::test]
async fn fixture_10_system_addendum_never_replays() {
    // OpenCode stores a prompt's `system` on its user message info, beside the parts (design 2026-10-14 §1.4): the "Orquester" block must stay
    // there.
    let mut messages = history_for(FIXTURE_10, ROOT_SESSION);
    let user = messages.iter_mut().find(|message| message["info"]["role"] == "user").unwrap();
    user["info"]["system"] = "<runtime_info>…</runtime_info>\n\n## Orquester\n\nYou are running inside Orquester's agent chat.".into();
    let projected = project("thread-1", messages).await;
    assert!(!projected.is_empty());
    assert!(!rt::json::stringify(&projected).contains("## Orquester"), "no projected event carries the block");
}

/// fixture 10: the host's own prompt after a restart replays as nothing, never as the user's words
#[rt::test]
async fn fixture_10_continuation_prompt_replays_as_nothing() {
    // OpenCode declares no promptless continuation, so a crash resume sends `CONTINUATION_PROMPT` as a real prompt, stored as plain text (no
    // `synthetic`); live, it is never a message row.
    let mut messages = history_for(FIXTURE_10, ROOT_SESSION);
    text_part(&mut messages[0])["text"] = CONTINUATION_PROMPT.into();

    let events = project("thread-1", messages).await;
    assert_eq!(said(&events), json!([["assistant_message", "alpha"], ["user_message", "Say the single word: bravo."]]));
}

/// fixture 10: a prompt no reply names — the user sent another first — still replays as theirs
#[rt::test]
async fn fixture_10_prompt_no_reply_names_still_replays() {
    // Real stores hold these: back-to-back "hello"s, a prompt a compaction overtook. OpenCode answers only the later one, so no assistant message
    // names the earlier as its `parentID`; live, both were the user's bubbles.
    let mut messages = history_for(FIXTURE_10, ROOT_SESSION);
    let mut orphan = messages[0].clone();
    orphan["info"]["id"] = "msg_orphan".into();
    let parts = orphan["parts"].as_array_mut().unwrap();
    parts.retain(|part| part["type"] == "text");
    for part in parts {
        part["id"] = "prt_orphan".into();
        part["messageID"] = "msg_orphan".into();
        part["text"] = "hello".into();
    }
    messages.insert(2, orphan);

    let mut items = items_of(&project("thread-1", messages.clone()).await);
    items.retain(|item| item["payload"]["itemType"] == "user_message");
    assert_eq!(
        rows(&items, &["turnId", "payload.detail"]),
        json!([
            [messages[1]["info"]["id"], "Say the single word: alpha."],
            ["msg_orphan", "hello"],
            [messages[3]["info"]["id"], "Say the single word: bravo."]
        ])
    );
}
