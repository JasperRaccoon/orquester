//! Port of apps/daemon/src/agent-host/store/tool-output.test.ts
//!
//! A tool call's streamed output, joined from the log (`GET …/items/:itemId/output`): the pure join over a log's events, then the real
//! pipeline: ingestion's `tool.output` rows, appended by the real store, read back by it.
use orq_agent_host_1::agent_host::services::{AppendInput, AppendResult, AppendableDomainEvent, IngestionDrainOptions};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{
    FakeClock, RecordingLiveness, RuntimeEventOverrides, counter_id_gen, runtime_event_json,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_store_1::agent_host::store::tool_output::{ToolOutputJoin, join_tool_output, tool_output_window};
use orq_agent_host_store_1::agent_host::store::tool_output_cache::{ToolOutputCache, ToolOutputCacheOptions, create_tool_output_cache};
use orq_agent_host_store_1::agent_host::store::{AgentThreadStore, ThreadStoreOptions, create_thread_store};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, ThreadActivityItem, ThreadItem, ThreadItemOutputResponse, ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse,
    command_output_text,
};
use orq_config_3::config_pkg::parse_agent_domain_event;
use rt::fs::sync;
use rt::testing::{TempDir, hold_file_calls, temp_dir};
use rt::{Deferred, Error, Promise, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

const AT: &str = "2026-09-23T10:00:00.000Z";
const MIB: usize = 1_048_576;

thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
/// One logged event, as the store decodes it back.
fn logged(kind: &str, payload: Value) -> Rc<DomainEvent> {
    let seq = SEQ.get() + 1;
    SEQ.set(seq);
    Rc::new(event_of(seq, "t1", &format!("ev-{seq}"), kind, payload))
}
fn event_of(seq: i64, thread_id: &str, event_id: &str, kind: &str, payload: Value) -> DomainEvent {
    json::from_value(json!({
        "seq": seq, "eventId": event_id, "threadId": thread_id, "type": kind, "payload": payload, "occurredAt": AT, "commandId": null,
        "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
/// The payload of a row of the call `tool_use_id`, as ingestion writes it: `extra` after the call's id.
fn row_payload(id: &str, activity_kind: &str, tool_use_id: Option<&str>, extra: Value) -> Value {
    let mut payload = json!({});
    if let Some(tool_use_id) = tool_use_id {
        payload["toolUseId"] = json!(tool_use_id);
    }
    if let (Some(payload), Value::Object(extra)) = (payload.as_object_mut(), extra) {
        payload.extend(extra);
    }
    json!({ "activity": {
        "kind": "activity", "id": id, "tone": "tool", "activityKind": activity_kind, "summary": activity_kind, "payload": payload,
        "turnId": "turn-1", "createdAt": AT, "updatedAt": AT,
    } })
}
fn row(id: &str, activity_kind: &str, tool_use_id: Option<&str>, extra: Value) -> Rc<DomainEvent> {
    logged("thread.activity-appended", row_payload(id, activity_kind, tool_use_id, extra))
}
fn chunk(id: &str, tool_use_id: &str, delta: impl Into<Value>) -> Rc<DomainEvent> {
    row(id, "tool.output", Some(tool_use_id), json!({ "streamKind": "command_output", "delta": delta.into() }))
}
fn command() -> Value {
    json!({ "itemType": "command_execution" })
}
fn joined(tool_use_id: &str, output: &str, complete: bool, truncated: bool) -> ThreadItemOutputResponse {
    ThreadItemOutputResponse { tool_use_id: tool_use_id.to_owned(), output: output.to_owned(), complete, truncated }
}
fn query(offset: impl Into<Option<i64>>, max_bytes: impl Into<Option<i64>>) -> ThreadItemOutputWindowQuery {
    ThreadItemOutputWindowQuery { offset: offset.into(), max_bytes: max_bytes.into() }
}

/// a call that streamed nothing answers an empty output; an item naming no call, a message and an unknown id answer null
#[test]
fn silent_call_is_empty_and_no_call_is_none() {
    let events = [
        row("start", "tool.started", Some("call-1"), command()),
        chunk("empty", "call-1", ""),
        chunk("odd", "call-1", 42),
        row("done", "tool.completed", Some("call-1"), command()),
        row("warn", "runtime.warning", None, json!({ "message": "careful" })),
        row("blank", "tool.completed", Some(""), command()),
        logged(
            "thread.message-sent",
            json!({ "messageId": "assistant:1", "role": "assistant", "text": "hi", "streaming": false, "turnId": "turn-1" }),
        ),
    ];
    assert_eq!(join_tool_output(&events, "done"), Some(joined("call-1", "", true, false)));
    for id in ["warn", "blank", "assistant:1", "never-written"] {
        assert_eq!(join_tool_output(&events, id), None, "{id}");
    }
}

/// the item's newest write names the call, as readItem reads it
#[test]
fn newest_write_names_the_call() {
    let events = [
        row("same", "tool.started", Some("old-call"), json!({})),
        chunk("o1", "old-call", "old\n"),
        chunk("o2", "new-call", "new\n"),
        row("same", "tool.updated", Some("new-call"), json!({})),
    ];
    assert_eq!(join_tool_output(&events, "same").unwrap().output, "new\n");
}

/// the cap cuts the join in-band, on a character boundary, and the completion after the cut is still reported
#[test]
fn cap_cuts_on_a_character_boundary() {
    let prefix = "a".repeat(8 * MIB - 2);
    let events = [
        chunk("o1", "call-1", prefix.as_str()),
        chunk("o2", "call-1", "語tail"),
        row("done", "tool.completed", Some("call-1"), json!({})),
    ];
    assert!(join_tool_output(&events, "done") == Some(joined("call-1", &prefix, true, true)));
}

/// toolOutputWindow windows a whole join: the default and widest sizes, the end, and the flags
#[test]
fn window_of_a_whole_join() {
    const TASK: &str = "bgshell:task-1";
    let whole = joined(TASK, "one\n  two\n", false, true);
    let window = |offset, text: &str, next_offset: Option<i64>| ThreadItemOutputWindowResponse {
        tool_use_id: TASK.to_owned(),
        offset,
        text: text.to_owned(),
        total_bytes: 10,
        next_offset,
        complete: false,
        truncated: true,
    };
    assert_eq!(tool_output_window(&whole, query(0, 4)), window(0, "one\n", Some(4)));
    assert_eq!(tool_output_window(&whole, query(4, 4)), window(4, "  tw", Some(8)));
    // No query at all: from 0, the default size: here the whole join, so no nextOffset.
    assert_eq!(tool_output_window(&whole, query(None, None)), window(0, "one\n  two\n", None));
    // Past the end: at the end, empty, no nextOffset.
    assert_eq!(tool_output_window(&whole, query(99, None)), window(10, "", None));
    // maxBytes below 1 is one character; above the widest window it is the widest window.
    assert_eq!(tool_output_window(&whole, query(None, 0)).text, "o");
    let wide = joined(TASK, &"x".repeat(MIB + 10), false, true);
    assert_eq!(tool_output_window(&wide, query(None, 10 * MIB as i64)).next_offset, Some(MIB as i64));
    assert_eq!(tool_output_window(&wide, query(None, None)).next_offset, Some(65_536));
    // Numbers no query string carries: an unbounded size is the widest, and any offset reads as bytes.
    assert_eq!(tool_output_window(&wide, query(None, i64::MAX)).next_offset, Some(MIB as i64));
    assert_eq!(tool_output_window(&whole, query(-5, 3)).offset, 0);
    assert_eq!(tool_output_window(&whole, query(i64::MAX, None)).offset, 10);
}

/// `ToolOutputJoin` answers the same windows from the events themselves, as they arrive: what is left of "a lone high surrogate at the
/// join's end …" (see NOT_PORTED.md).
#[test]
fn join_grows_with_its_events() {
    let mut join = ToolOutputJoin::new("call-1");
    let window = |text: &str, total_bytes| ThreadItemOutputWindowResponse {
        tool_use_id: "call-1".to_owned(),
        offset: 0,
        text: text.to_owned(),
        total_bytes,
        next_offset: None,
        complete: false,
        truncated: false,
    };
    join.push(&chunk("o1", "call-1", "a\u{fffd}"));
    assert_eq!(join.window(query(0, 10)), window("a\u{fffd}", 4));
    join.push(&chunk("o2", "call-1", "😀b"));
    assert_eq!(join.window(query(None, None)), window("a\u{fffd}😀b", 9));
}

// --- the real pipeline ---

fn temp_root() -> TempDir {
    temp_dir("orq-tool-output-")
}
fn events_path_of(root: &TempDir) -> String {
    root.join("threads/t1/events.ndjson")
}
fn size_of(path: &str) -> i64 {
    sync::stat(path).unwrap().size
}

fn created() -> AppendableDomainEvent {
    created_as("e-created", "thread.created", json!({
        "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc-1",
        "home": "account", "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required",
    }))
}
/// `{ ...created("t1"), eventId, type, payload }`.
fn created_as(event_id: &str, kind: &str, payload: Value) -> AppendableDomainEvent {
    event_of(0, "t1", event_id, kind, payload)
}

/// A store over a directory, closed when the test ends, before the directory goes.
struct TestStore(Rc<dyn AgentThreadStore>);
impl Deref for TestStore {
    type Target = Rc<dyn AgentThreadStore>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Drop for TestStore {
    fn drop(&mut self) {
        self.0.close();
    }
}
fn open(root: &TempDir) -> TestStore {
    TestStore(create_thread_store(ThreadStoreOptions { root_dir: root.path().to_owned(), ..ThreadStoreOptions::default() }))
}
/// A real temporary store.
fn temp_store() -> (TestStore, TempDir) {
    let root = temp_root();
    (open(&root), root)
}

type Whole = Option<ThreadItemOutputResponse>;
type Window = Option<ThreadItemOutputWindowResponse>;

fn appending(store: &TestStore, events: Vec<AppendableDomainEvent>) -> Promise<rt::Result<AppendResult>> {
    store.append(AppendInput { thread_id: "t1".to_owned(), events, receipt: None })
}
async fn append(store: &TestStore, events: Vec<AppendableDomainEvent>) -> AppendResult {
    appending(store, events).await.unwrap()
}
async fn read_whole(store: &TestStore, item_id: &str) -> Whole {
    store.read_tool_output("t1", item_id).unwrap().await.unwrap()
}
async fn read_window(store: &TestStore, item_id: &str, window: ThreadItemOutputWindowQuery) -> Window {
    store.read_tool_output_window("t1", item_id, window).unwrap().await.unwrap()
}
/// The text of the window at the start.
async fn read_text(store: &TestStore, item_id: &str) -> String {
    read_window(store, item_id, query(None, None)).await.unwrap().text
}
async fn read_item(store: &TestStore, item_id: &str) -> Option<ThreadItem> {
    store.read_item("t1", item_id).unwrap().await.unwrap()
}
async fn read_activity(store: &TestStore, item_id: &str) -> Rc<ThreadActivityItem> {
    match read_item(store, item_id).await {
        Some(ThreadItem::Activity(activity)) => activity,
        other => panic!("{item_id} is no activity: {other:?}"),
    }
}
async fn title_of(store: &TestStore, item_id: &str) -> Value {
    read_activity(store, item_id).await.payload["title"].clone()
}
/// A message's text and whether it still streams.
async fn read_message(store: &TestStore, item_id: &str) -> Option<(String, bool)> {
    match read_item(store, item_id).await {
        Some(ThreadItem::Message(message)) => Some((message.text.clone(), message.streaming)),
        _ => None,
    }
}

/// a background shell's output, as ingestion writes it, is joined back whole by the store — its completion holds none
#[rt::test]
async fn background_shell_output_is_joined_back_whole() {
    let (store, _root) = temp_store();
    append(&store, vec![created()]).await;
    // The real ingestion, its real slimming, appending through the real store.
    let sink = store.0.clone();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(
            Rc::new(move |thread_id, events| {
                let appended = sink.append(AppendInput { thread_id: thread_id.to_owned(), events, receipt: None });
                Box::pin(async move { appended.await.map(|_| ()) })
            }),
            Rc::new(RecordingLiveness),
        )
    });
    // The shell's rows as the Claude normaliser builds them (`open_background_shell_item`, `background_shell_output`,
    // `close_background_shell_item`): its own item id, stamped with the task as its agent.
    let shell = |event_id: Option<&str>| RuntimeEventOverrides {
        event_id: event_id.map(str::to_owned),
        turn_id: Some("turn-1".to_owned()),
        item_id: Some(SHELL.to_owned()),
        agent_id: Some("task-1".to_owned()),
        ..Default::default()
    };
    let call_2 = || RuntimeEventOverrides { turn_id: Some("turn-1".to_owned()), item_id: Some("call-2".to_owned()), ..Default::default() };
    let ingest = async |kind: &str, payload: Value, overrides| ingestion.ingest(runtime_event_json(kind, payload, overrides)).await.unwrap();
    let drain = async || ingestion.drain(IngestionDrainOptions::default()).await.unwrap();

    let mut data = json!({ "toolName": "Bash", "input": { "command": "make -j8", "description": "Build" }, "background": true });
    let item = |status: &str, data: &Value| {
        json!({ "itemType": "command_execution", "status": status, "title": "Background shell", "agentId": "task-1", "data": data })
    };
    ingest("item.started", item("inProgress", &data), shell(Some("shell-start"))).await;
    let chunks = ["make: entering\n", "  [ 50%] cc a.o\n", "\n  [100%] linked\n"];
    for delta in chunks {
        ingest("content.delta", json!({ "streamKind": "command_output", "delta": delta }), shell(None)).await;
        // Another call streams in between: its output never joins the shell's.
        ingest("content.delta", json!({ "streamKind": "command_output", "delta": "noise\n" }), call_2()).await;
        drain().await;
    }
    data["exitCode"] = json!(0);
    ingest("item.completed", item("completed", &data), shell(Some("shell-done"))).await;
    drain().await;
    store.drain().await.unwrap();

    // The completion is stored whole, and still holds no output: the chunks are the only copy of it.
    let completion = read_activity(&store, "shell-done").await;
    assert_eq!(command_output_text(completion.payload.get("data")), None);

    let whole = Some(joined(SHELL, &chunks.concat(), true, false));
    assert_eq!(read_whole(&store, "shell-done").await, whole);
    assert_eq!(read_whole(&store, "shell-start").await, whole);
    assert_eq!(read_whole(&store, "never-written").await, None);
}

// --- the store's cache: windows from the log's tail ---

thread_local!(static APPENDED: Cell<u32> = const { Cell::new(0) });
fn next_id(prefix: &str) -> String {
    APPENDED.set(APPENDED.get() + 1);
    format!("{prefix}-{}", APPENDED.get())
}
/// A row of the call `tool_use_id`, as ingestion hands it to the store.
fn appendable(id: &str, activity_kind: &str, tool_use_id: Option<&str>, extra: Value) -> AppendableDomainEvent {
    event_of(0, "t1", &next_id("e"), "thread.activity-appended", row_payload(id, activity_kind, tool_use_id, extra))
}
fn started() -> AppendableDomainEvent {
    appendable("start", "tool.started", Some(SHELL), command())
}
fn streamed(id: &str, tool_use_id: &str, delta: &str) -> AppendableDomainEvent {
    appendable(id, "tool.output", Some(tool_use_id), json!({ "streamKind": "command_output", "delta": delta }))
}
fn noise(id: &str) -> AppendableDomainEvent {
    appendable(id, "runtime.warning", None, json!({ "message": format!("noise {}", "·".repeat(200)) }))
}
fn reverted() -> AppendableDomainEvent {
    event_of(0, "t1", &next_id("e-revert"), "thread.reverted", json!({ "turnCount": 0 }))
}
fn message_delta(message_id: &str, text: &str, streaming: bool) -> AppendableDomainEvent {
    let payload = json!({ "messageId": message_id, "role": "assistant", "text": text, "streaming": streaming, "turnId": null });
    event_of(0, "t1", &next_id("e-msg"), "thread.message-sent", payload)
}

/// Every window of an item's call, chained from 0 through nextOffset, each checked against the one before it.
async fn page_all(store: &TestStore, item_id: &str, max_bytes: i64) -> (String, Vec<ThreadItemOutputWindowResponse>) {
    let (mut windows, mut text, mut offset) = (vec![], String::new(), 0);
    loop {
        let window = read_window(store, item_id, query(offset, max_bytes)).await;
        let window = window.unwrap_or_else(|| panic!("{item_id} names a call"));
        assert_eq!(window.offset, offset, "every window starts where the last one ended");
        let bytes = window.text.len() as i64;
        assert!(bytes <= max_bytes || window.text.chars().count() == 1, "a {bytes}-byte window at maxBytes {max_bytes}");
        text.push_str(&window.text);
        let (next, total) = (window.next_offset, window.total_bytes);
        windows.push(window);
        let Some(next) = next else {
            assert_eq!(offset + bytes, total, "the last window ends at the end");
            return (text, windows);
        };
        assert_eq!(next, offset + bytes, "nextOffset is offset + the window's UTF-8 bytes");
        offset = next;
    }
}

const SHELL: &str = "bgshell:task-1";

/// A window of the shell's output that ends at its end.
fn shell_window(offset: i64, text: &str, total_bytes: i64, complete: bool) -> Window {
    let text = text.to_owned();
    Some(ThreadItemOutputWindowResponse {
        tool_use_id: SHELL.to_owned(),
        offset,
        text,
        total_bytes,
        next_offset: None,
        complete,
        truncated: false,
    })
}

/// readToolOutputWindow pages a call's join to the byte: the windows are the whole join's bytes, for any window size
#[rt::test]
async fn windows_page_the_join_to_the_byte() {
    let (store, _root) = temp_store();
    append(&store, vec![created(), started()]).await;
    // Multi-byte characters, and another call streaming in between.
    let many = "😀語é!\n".repeat(50);
    let deltas = ["$ make\n", &many, "tail 😀", " paired\n", "", "done\n"];
    for (i, delta) in deltas.into_iter().enumerate() {
        let events =
            vec![streamed(&format!("o{i}"), SHELL, delta), streamed(&format!("x{i}"), "call-2", "another call\n"), noise(&format!("n{i}"))];
        append(&store, events).await;
    }
    let done = json!({ "itemType": "command_execution", "status": "completed" });
    append(&store, vec![appendable("done", "tool.completed", Some(SHELL), done)]).await;

    let whole = deltas.concat();
    let total = whole.len() as i64;
    assert_eq!(read_whole(&store, "done").await, Some(joined(SHELL, &whole, true, false)));
    for max_bytes in [1, 3, 7, 100, 4_096] {
        let (text, windows) = page_all(&store, "done", max_bytes).await;
        assert!(text == whole, "maxBytes {max_bytes}: byte-exact");
        for window in windows {
            let flags = (window.tool_use_id.as_str(), window.total_bytes, window.complete, window.truncated);
            assert_eq!(flags, (SHELL, total, true, false));
        }
    }
    // Any row of the call names the same join; a row naming no call, and an id never written, name none.
    assert_eq!(read_window(&store, "o3", query(None, 5)).await.unwrap().text, "$ mak");
    assert_eq!(read_window(&store, "start", query(None, None)).await.unwrap().total_bytes, total);
    assert_eq!(read_window(&store, "n1", query(None, None)).await, None);
    assert_eq!(read_window(&store, "never-written", query(None, None)).await, None);
    // An offset inside a character starts at it; one past the end answers the end, empty, with no nextOffset.
    let inside = read_window(&store, "done", query(8, 4)).await.unwrap();
    assert_eq!((inside.offset, inside.text.as_str()), (7, "😀"));
    assert_eq!(read_window(&store, "done", query(total + 50, 4)).await, shell_window(total, "", total, true));
}

/// a running call's windows continue across appends: totalBytes grows, and complete flips when its completion lands
#[rt::test]
async fn running_call_windows_continue_across_appends() {
    let (store, _root) = temp_store();
    append(&store, vec![created(), started(), streamed("o1", SHELL, "one\n")]).await;
    assert_eq!(read_window(&store, "start", query(0, 100)).await, shell_window(0, "one\n", 4, false));
    let other_done = appendable("other-done", "tool.completed", Some("call-2"), command());
    append(&store, vec![noise("n1"), other_done, streamed("o2", SHELL, "  two\n")]).await;
    assert_eq!(read_window(&store, "start", query(4, 100)).await, shell_window(4, "  two\n", 10, false));
    append(&store, vec![appendable("done", "tool.completed", Some(SHELL), command())]).await;
    assert_eq!(read_window(&store, "start", query(10, 100)).await, shell_window(10, "", 10, true));
    assert_eq!(read_whole(&store, "start").await, Some(joined(SHELL, "one\n  two\n", true, false)));
}

/// a revert appended after the cache filled changes nothing: a rewind unprints nothing
#[rt::test]
async fn revert_unprints_nothing() {
    let (store, _root) = temp_store();
    append(&store, vec![created(), started(), streamed("o1", SHELL, "before\n")]).await;
    assert_eq!(read_text(&store, "start").await, "before\n");
    let events = vec![streamed("o2", SHELL, "in a turn the rewind removed\n"), reverted(), streamed("o3", SHELL, "after\n")];
    append(&store, events).await;
    assert_eq!(read_text(&store, "start").await, "before\nin a turn the rewind removed\nafter\n");
    assert_eq!(read_whole(&store, "start").await.unwrap().output, "before\nin a turn the rewind removed\nafter\n");
}

/// deleteThread drops the thread's cache: a thread recreated under the same id answers its own output and items
#[rt::test]
async fn delete_thread_drops_the_cache() {
    let (store, _root) = temp_store();
    let titled = |title: &str| {
        appendable("start", "tool.started", Some(SHELL), json!({ "itemType": "command_execution", "title": title }))
    };
    append(&store, vec![created(), titled("old"), streamed("o1", SHELL, "old output\n")]).await;
    assert_eq!(read_text(&store, "start").await, "old output\n");
    assert_eq!(title_of(&store, "start").await, "old");
    store.delete_thread("t1").await.unwrap();
    assert_eq!(read_window(&store, "start", query(None, None)).await, None, "gone with its log");
    // The same ids and the same line layout: only the log itself tells them apart.
    append(&store, vec![created(), titled("new"), streamed("o1", SHELL, "new output\n")]).await;
    assert_eq!(read_text(&store, "start").await, "new output\n");
    assert_eq!(title_of(&store, "start").await, "new");
}

/// a torn fragment on disk (a crash mid-append) is cut before the first window, and never appears in one
#[rt::test]
async fn torn_fragment_never_appears_in_a_window() {
    let root = temp_root();
    let writer = open(&root);
    append(&writer, vec![created(), started(), streamed("o1", SHELL, "whole\n")]).await;
    drop(writer);
    let events_path = events_path_of(&root);
    let size = size_of(&events_path);
    // A chunk of the call whose line never got its end.
    let mut torn = streamed("o2", SHELL, "TORN");
    torn.seq = 4;
    let torn = json::stringify(&torn);
    sync::append_file(&events_path, &torn[..torn.len() - 3]).unwrap();
    let store = open(&root);
    assert_eq!(read_window(&store, "start", query(None, None)).await, shell_window(0, "whole\n", 6, false));
    assert_eq!(size_of(&events_path), size, "the fragment was cut");
    // What lands next is joined after the whole line, never after the fragment.
    append(&store, vec![streamed("o3", SHELL, "next\n")]).await;
    assert_eq!(read_text(&store, "start").await, "whole\nnext\n");
}

/// concurrent windows of one call never join a chunk twice
#[rt::test]
async fn concurrent_windows_join_each_chunk_once() {
    let (store, _root) = temp_store();
    append(&store, vec![created(), started()]).await;
    let lines: Vec<String> = (0..30).map(|i| format!("line {i}\n")).collect();
    let events = lines.iter().enumerate().flat_map(|(i, line)| [streamed(&format!("o{i}"), SHELL, line), noise(&format!("n{i}"))]);
    append(&store, events.collect()).await;
    let started_at = |offset| store.read_tool_output_window("t1", "start", query(offset, 1_000)).unwrap();
    let windows: Vec<_> = (0..6).map(|i| started_at(i * 7)).collect();
    let whole = lines.concat();
    for (i, window) in windows.into_iter().enumerate() {
        let offset = i * 7;
        assert_eq!(window.await.unwrap(), shell_window(offset as i64, &whole[offset..], whole.len() as i64, false));
    }
    // A page racing an append joins each chunk once.
    let late = started_at(0);
    let appended = appending(&store, vec![streamed("o-late", SHELL, "late\n")]);
    let late = late.await.unwrap().unwrap().text;
    appended.await.unwrap();
    let with_late = format!("{whole}late\n");
    assert!(late == whole || late == with_late);
    assert_eq!(started_at(0).await.unwrap().unwrap().text, with_late);
}

/// readItem follows updated item payloads after its cache was filled
#[rt::test]
async fn read_item_follows_updates() {
    let (store, _root) = temp_store();
    let titled = |kind, title: &str| appendable("x", kind, Some("call-1"), json!({ "itemType": "command_execution", "title": title }));
    append(&store, vec![created(), titled("tool.started", "v1"), noise("n1")]).await;
    assert_eq!(title_of(&store, "x").await, "v1");
    append(&store, vec![noise("n2"), titled("tool.updated", "v2"), noise("n3")]).await;
    let item = read_activity(&store, "x").await;
    assert_eq!((item.activity_kind.to_string().as_str(), &item.payload["title"]), ("tool.updated", &json!("v2")));
}

/// readItem reconstructs a multipart message whose earlier deltas aged out of the resident window
#[rt::test]
async fn read_item_rebuilds_an_aged_out_message() {
    let (store, _root) = temp_store();
    let mut events = vec![created(), message_delta("old", "first ", true)];
    events.extend((0..2_201).map(|i| message_delta(&format!("noise-{i}"), &format!("message {i}"), false)));
    events.extend((0..601).map(|i| noise(&format!("activity-{i}"))));
    events.extend([message_delta("old", "last", true), message_delta("old", "", false)]);
    append(&store, events).await;
    assert_eq!(read_message(&store, "old").await, Some(("first last".to_owned(), false)));
}

/// full message reads preserve rewind survival and exclusion after window retention
#[rt::test]
async fn full_message_reads_follow_rewinds() {
    let (store, _root) = temp_store();
    let turn = |turn_id: &str| {
        let payload = json!({ "turnId": turn_id, "messageId": "", "interactionMode": "default" });
        created_as(&format!("start-{turn_id}"), "thread.turn-start-requested", payload)
    };
    let in_turn = |id: &str, text: &str, turn_id: &str| {
        let payload = json!({ "messageId": id, "role": "assistant", "text": text, "streaming": false, "turnId": turn_id });
        created_as(id, "thread.message-sent", payload)
    };
    let mut events = vec![created(), turn("turn-1"), in_turn("keep", "retained answer", "turn-1")];
    events.extend([turn("turn-2"), in_turn("drop", "removed answer", "turn-2")]);
    events.extend((0..2_201).map(|i| in_turn(&format!("noise-{i}"), &format!("message {i}"), "turn-2")));
    events.push(created_as("rewind", "thread.reverted", json!({ "turnCount": 1 })));
    append(&store, events).await;
    assert_eq!(read_message(&store, "keep").await.unwrap().0, "retained answer");
    assert_eq!(read_item(&store, "drop").await, None);
}

/// an item line that no longer checks out under its cursor is read from the whole log, and the cursor starts over
#[rt::test]
async fn rewritten_item_line_is_read_from_the_whole_log() {
    let (store, root) = temp_store();
    let titled = |kind, title: &str| appendable("x", kind, Some("call-1"), json!({ "title": title }));
    append(&store, vec![created(), titled("tool.started", "v1")]).await;
    let newest = append(&store, vec![titled("tool.updated", "v2")]).await;
    assert_eq!(title_of(&store, "x").await, "v2");
    // The newest write's line, rewritten in place under the store (same length): it is now another item's.
    let events_path = events_path_of(&root);
    let start = newest.positions[0].byte_offset as usize;
    let line = start..start + newest.positions[0].byte_length as usize;
    let mut bytes = sync::read_file(&events_path).unwrap();
    let rewritten = std::str::from_utf8(&bytes[line.clone()]).unwrap().replacen(r#""id":"x""#, r#""id":"y""#, 1);
    assert_ne!(rewritten.as_bytes(), &bytes[line.clone()], "precondition: the line named x");
    assert_eq!(rewritten.len(), line.len());
    bytes[line].copy_from_slice(rewritten.as_bytes());
    sync::write_file(&events_path, &bytes).unwrap();
    // The log decides: x's newest write is now its first.
    assert_eq!(title_of(&store, "x").await, "v1");
    assert_eq!(title_of(&store, "x").await, "v1");
}

/// a line that does not decode ends the join for good, as it ends readLog: nothing past it is ever joined or re-read
#[rt::test]
async fn undecodable_line_ends_the_join() {
    let root = temp_root();
    let writer = open(&root);
    append(&writer, vec![created(), started(), streamed("o1", SHELL, "before\n")]).await;
    drop(writer);
    sync::append_file(&events_path_of(&root), "not a line of the log\n").unwrap();
    let store = open(&root);
    append(&store, vec![streamed("o2", SHELL, "after\n")]).await;
    assert_eq!(read_whole(&store, "start").await.unwrap().output, "before\n");
    assert_eq!(read_text(&store, "start").await, "before\n");
    append(&store, vec![streamed("o3", SHELL, "later\n")]).await;
    assert_eq!(read_text(&store, "start").await, "before\n");
    assert_eq!(read_item(&store, "o3").await, None, "an item written past it does not exist for any reader");
}

/// Write a whole log file, one decoded event per line.
fn write_log(file: &str, events: &[Rc<DomainEvent>]) {
    let lines: String = events.iter().map(|event| format!("{}\n", json::stringify(&**event))).collect();
    sync::write_file(file, lines).unwrap();
}

/// The tool-output cache over one log file a test writes itself, so its committed length is simply the file's, with the store's own line
/// decoding. What the store never does to its log (rewrite it, replace it mid-scan) is what these tests do.
fn file_cache(file: &str) -> Rc<ToolOutputCache> {
    let (path, measured) = (file.to_owned(), file.to_owned());
    create_tool_output_cache(ToolOutputCacheOptions {
        events_path: Rc::new(move |_| path.clone()),
        committed_length: Rc::new(move |_| {
            let file = measured.clone();
            Box::pin(async move { Ok(rt::fs::stat(&file).await?.size) })
        }),
        decode_line: Rc::new(|line| {
            let line = json::parse(line).ok()?;
            parse_agent_domain_event(&line)?;
            json::from_value(line).ok()
        }),
        now: Rc::new(|| 0),
        decode_slice_ms: 8,
        yield_to_loop: Rc::new(|| Box::pin(rt::promise::tick())),
    })
}

/// a log that does not continue an entry's cursor — rewritten, or shorter — is read again from its start
#[rt::test]
async fn rewritten_log_is_read_from_its_start() {
    let root = temp_root();
    let file = root.join("events.ndjson");
    let cache = file_cache(&file);
    let text = async || cache.window("t1", "start", query(None, None)).await.unwrap().unwrap().text;
    SEQ.set(0);
    let start = row("start", "tool.started", Some(SHELL), command());
    write_log(&file, &[start.clone(), chunk("o1", SHELL, "old\n")]);
    assert_eq!(text().await, "old\n");
    // The same first line, then another log whose line two is one byte longer: the cursor now sits on its newline, which reads as an empty line
    // followed by a line carrying the cursor's seq + 1, never the next line the store wrote.
    SEQ.set(1);
    write_log(&file, &[start.clone(), chunk("o1", SHELL, "new!\n"), chunk("o2", SHELL, "more\n")]);
    assert_eq!(text().await, "new!\nmore\n");
    // Two more bytes: the cursor falls inside a line, whose tail does not decode.
    SEQ.set(1);
    write_log(&file, &[start.clone(), chunk("o1", SHELL, "newer!\n"), chunk("o2", SHELL, "more\n")]);
    assert_eq!(text().await, "newer!\nmore\n");
    // Shorter than the cursor: not the log it read either.
    write_log(&file, &[start]);
    assert_eq!(cache.window("t1", "start", query(None, None)).await.unwrap(), shell_window(0, "", 0, false));
}

/// a thread deleted while its output is read returns only the recreated thread's output
#[rt::test]
async fn deletion_during_a_read_answers_the_recreated_thread() {
    let (store, _root) = temp_store();
    let bare = || appendable("start", "tool.started", Some(SHELL), json!({}));
    append(&store, vec![created(), bare(), streamed("o1", SHELL, "old\n")]).await;
    // Park the race in the output join, after the item lookup is cached.
    read_item(&store, "start").await;
    let (reading, resumed) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (is_reading, resume, paused) = (reading.promise(), resumed.promise(), Cell::new(false));
    let _hold = hold_file_calls(move |call, _| {
        if call != "read" || paused.replace(true) {
            return Box::pin(async { Ok(()) });
        }
        reading.resolve(());
        let resume = resume.clone();
        Box::pin(async move {
            resume.await;
            Ok(())
        })
    });
    let pending = store.read_tool_output_window("t1", "start", query(None, None)).unwrap();
    is_reading.await;
    store.delete_thread("t1").await.unwrap();
    append(&store, vec![created(), bare(), streamed("o1", SHELL, "new\n")]).await;
    assert!(!pending.is_settled(), "precondition: the read spans the deletion");
    resumed.resolve(());
    assert_eq!(pending.await.unwrap(), shell_window(0, "new\n", 4, false));
}

/// a line whose seq does not climb ends a cold build's join for good, as it ends readLog
#[rt::test]
async fn repeated_seq_ends_the_join() {
    let root = temp_root();
    root.write("threads/t1/events.ndjson", "");
    SEQ.set(0);
    let mut log = vec![row("start", "tool.started", Some(SHELL), command()), chunk("o1", SHELL, "before\n")];
    SEQ.set(1);
    log.push(chunk("o2", SHELL, "a repeated seq\n"));
    log.push(chunk("o3", SHELL, "after it\n"));
    write_log(&events_path_of(&root), &log);
    let store = open(&root);
    assert_eq!(read_whole(&store, "start").await.unwrap().output, "before\n", "readLog stops there");
    assert_eq!(read_text(&store, "start").await, "before\n");
    append(&store, vec![streamed("o4", SHELL, "appended later\n")]).await;
    assert_eq!(read_text(&store, "start").await, "before\n");
}

/// an append that fails and is rolled back never reaches the cache — not even read while its bytes were on disk
#[rt::test]
async fn rolled_back_append_never_reaches_the_cache() {
    let (store, root) = temp_store();
    append(&store, vec![created(), started(), streamed("o1", SHELL, "one\n")]).await;
    assert_eq!(read_text(&store, "start").await, "one\n");
    let events_path = events_path_of(&root);
    let committed = size_of(&events_path);

    // The batch lands on disk, then its fsync fails: while the append is still in flight, a window and the whole join are read. The window reads
    // only what appends have reported; `read_log` reads to the end of the file.
    let during: Rc<RefCell<Option<(Window, Whole)>>> = Rc::default();
    let (reader, seen) = (store.0.clone(), during.clone());
    let hold = hold_file_calls(move |call, _| {
        if call != "fsync" {
            return Box::pin(async { Ok(()) });
        }
        let (reader, seen) = (reader.clone(), seen.clone());
        Box::pin(async move {
            let window = reader.read_tool_output_window("t1", "start", query(None, None)).unwrap().await?;
            let whole = reader.read_tool_output("t1", "start").unwrap().await?;
            seen.replace(Some((window, whole)));
            Err(Error::new("EIO: fsync failed").with_code("EIO"))
        })
    });
    let failed = appending(&store, vec![streamed("o2", SHELL, "never acknowledged\n")]).await;
    drop(hold);
    assert!(failed.unwrap_err().to_string().contains("EIO"));
    let (window, whole) = during.take().expect("the fsync was reached");
    assert_eq!(whole.unwrap().output, "one\nnever acknowledged\n", "precondition: the batch was on disk while it was read");
    assert_eq!(window.unwrap().text, "one\n", "an append in flight is not committed: the cache never saw it");
    assert_eq!(size_of(&events_path), committed, "the failed batch was rolled back");

    // What lands next continues the cursor: read by the tail, never from the start.
    append(&store, vec![streamed("o3", SHELL, "two\n")]).await;
    assert_eq!(read_text(&store, "start").await, "one\ntwo\n");
    assert_eq!(read_whole(&store, "start").await.unwrap().output, "one\ntwo\n");
}
