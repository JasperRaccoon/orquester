//! Port of apps/daemon/src/agent-host/ingestion/secret-masking.test.ts
//!
//! A session-tool secret split across streamed chunks: ingestion joins assistant deltas and tool output into the rows
//! it writes, and the redactor masks AFTER that join, holding back a tail that could still begin a value, across the 250 ms flush boundary too. On the
//! runtime's paused clock; nothing sleeps.
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions};
use orq_agent_host_2::agent_host::session_tools::secret_redaction::SessionSecretRedactor;
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{
    FakeClock, RecordingLiveness, RecordingSink, RuntimeEventOverrides, counter_id_gen, reset_runtime_event_counter, runtime_event_json, settle,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::SECRET_REDACTED_TEXT;
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

const VALUE: &str = "Zq7-tango-4711-Kx";

struct Harness {
    ingestion: Rc<dyn Ingestion>,
    sink: Rc<RecordingSink>,
    redactor: Rc<SessionSecretRedactor>,
    clock: Rc<FakeClock>,
}
fn harness() -> Harness {
    reset_runtime_event_counter();
    let clock = FakeClock::new(None);
    let sink = RecordingSink::new();
    let redactor = Rc::new(SessionSecretRedactor::default());
    redactor.remember("t1", &[VALUE.to_owned()]);
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(None)),
        secrets: Some(redactor.clone()),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    Harness { ingestion, sink, redactor, clock }
}
impl Harness {
    /// One event of `turn-1` on `item_id`.
    async fn ingest(&self, item_id: &str, kind: &str, payload: Value) {
        let on = RuntimeEventOverrides { turn_id: Some("turn-1".to_owned()), item_id: Some(item_id.to_owned()), ..Default::default() };
        self.ingestion.ingest(runtime_event_json(kind, payload, on)).await.unwrap();
    }
    async fn delta(&self, item_id: &str, stream_kind: &str, delta: impl Into<String>) {
        self.ingest(item_id, "content.delta", json!({ "streamKind": stream_kind, "delta": delta.into() })).await;
    }
    async fn say(&self, delta: impl Into<String>) {
        self.delta("item-1", "assistant_text", delta).await;
    }
    async fn turn_completed(&self) {
        self.ingest("item-1", "turn.completed", json!({ "state": "completed" })).await;
        self.drain().await;
    }
    async fn call(&self, item_id: &str, kind: &str, status: &str, data: Value) {
        self.ingest(item_id, kind, json!({ "itemType": "command_execution", "status": status, "data": data })).await;
    }
    async fn drain(&self) {
        self.ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    }
    /// 250 ms pass, and what they flush is written.
    async fn flush_window(&self) {
        self.clock.advance(250);
        rt::time::advance(250).await;
        settle().await;
    }
    fn message_text(&self) -> String {
        self.sink.messages().iter().map(|event| event.payload.text.clone()).collect()
    }
    fn output_text(&self, tool_use_id: &str) -> String {
        let rows = self.sink.activities().into_iter().map(|event| json::to_value(&event.payload.activity));
        let output = rows.filter(|row| row["activityKind"] == "tool.output" && row["payload"]["toolUseId"] == tool_use_id);
        output.map(|row| row["payload"]["delta"].as_str().unwrap().to_owned()).collect()
    }
    /// `needle` is in none of the rows handed to the store.
    fn never_written(&self, needle: &str) -> bool {
        !self.sink.events().iter().any(|event| json::stringify(event).contains(needle))
    }
}

/// a value split across two assistant deltas in one flush
#[rt::test(paused)]
async fn a_value_split_across_two_deltas_in_one_flush() {
    let h = harness();
    h.say(format!("Using {}", &VALUE[..6])).await;
    h.say(format!("{} now.", &VALUE[6..])).await;
    h.turn_completed().await;
    assert_eq!(h.message_text(), format!("Using {SECRET_REDACTED_TEXT} now."));
}

/// a value split across a flush boundary: the tail waits for the next chunk
#[rt::test(paused)]
async fn a_value_split_across_a_flush_boundary() {
    let h = harness();
    h.say(format!("The key is {}", &VALUE[..9])).await;
    h.flush_window().await;
    // The first flush went out without the tail that could begin the value.
    assert_eq!(h.message_text(), "The key is ");
    h.say(format!("{}, done.", &VALUE[9..])).await;
    h.flush_window().await;
    h.turn_completed().await;
    let all = h.message_text();
    assert!(!all.contains(VALUE));
    assert_eq!(all, format!("The key is {SECRET_REDACTED_TEXT}, done."));
    assert!(h.never_written(VALUE));
}

/// a held tail that turns out not to be the value is released at the message's end
#[rt::test(paused)]
async fn a_held_tail_is_released_at_the_messages_end() {
    let h = harness();
    h.say("ends with Zq7").await;
    h.flush_window().await;
    h.turn_completed().await;
    assert_eq!(h.message_text(), "ends with Zq7");
    assert!(!h.sink.messages().last().unwrap().payload.streaming, "the closing row still comes last");
}

/// a value split across two tool.output chunks, across a flush
#[rt::test(paused)]
async fn a_value_split_across_two_tool_output_chunks() {
    let h = harness();
    h.call("call-1", "item.started", "inProgress", json!({ "command": "env" })).await;
    h.delta("call-1", "command_output", format!("TOKEN={}", &VALUE[..5])).await;
    h.flush_window().await;
    h.delta("call-1", "command_output", format!("{}\nHOME=/x\n", &VALUE[5..])).await;
    h.flush_window().await;
    h.call("call-1", "item.completed", "completed", json!({ "command": "env" })).await;
    h.drain().await;
    assert_eq!(h.output_text("call-1"), format!("TOKEN={SECRET_REDACTED_TEXT}\nHOME=/x\n"));
    assert!(h.never_written(VALUE));
}

/// a value that begins with another held value is masked whole across chunks
#[rt::test(paused)]
async fn a_value_that_begins_with_another_held_value_is_masked_whole() {
    let h = harness();
    h.redactor.remember("t1", &[format!("{VALUE}-long-tail")]);
    for delta in [format!("TOKEN={VALUE}"), format!("-long-tail\nOTHER={VALUE}")] {
        h.delta("call-prefix", "command_output", delta).await;
        h.flush_window().await;
    }
    // The last chunk ends in the shorter value: held as the longer one's beginning, released masked.
    h.call("call-prefix", "item.completed", "completed", json!({})).await;
    h.drain().await;
    assert_eq!(h.output_text("call-prefix"), format!("TOKEN={SECRET_REDACTED_TEXT}\nOTHER={SECRET_REDACTED_TEXT}"));
}

async fn a_value_split_across_two_plan_chunks(kind: &str) {
    let h = harness();
    for delta in [format!("# Plan\nuse {}", &VALUE[..9]), format!("{}, end Zq7", &VALUE[9..])] {
        h.ingest("item-1", kind, json!({ "streamKind": "plan_text", "delta": delta })).await;
        h.flush_window().await;
    }
    h.turn_completed().await;
    let rows = h.sink.activities().into_iter().map(|event| json::to_value(&event.payload.activity));
    let plans: Vec<String> = rows.map(|row| row["payload"]["planMarkdown"].as_str().unwrap().to_owned()).collect();
    let masked = format!("# Plan\nuse {SECRET_REDACTED_TEXT}, end ");
    assert_eq!(plans, ["# Plan\nuse ".to_owned(), masked.clone(), format!("{masked}Zq7")]);
}

/// a value split across two content.delta chunks of a plan
#[rt::test(paused)]
async fn a_value_split_across_two_content_delta_chunks_of_a_plan() {
    a_value_split_across_two_plan_chunks("content.delta").await;
}
/// a value split across two turn.proposed.delta chunks of a plan
#[rt::test(paused)]
async fn a_value_split_across_two_turn_proposed_delta_chunks_of_a_plan() {
    a_value_split_across_two_plan_chunks("turn.proposed.delta").await;
}

/// a tool's held tail is released when its call ends
#[rt::test(paused)]
async fn a_tools_held_tail_is_released_when_its_call_ends() {
    let h = harness();
    h.delta("call-3", "command_output", "tail Zq7").await;
    h.flush_window().await;
    h.call("call-3", "item.completed", "completed", json!({})).await;
    h.drain().await;
    assert_eq!(h.output_text("call-3"), "tail Zq7");
    let kinds = h.sink.activity_kinds();
    let last = |kind: &str| kinds.iter().rposition(|other| other == kind);
    assert!(last("tool.completed").is_some() && last("tool.output") < last("tool.completed"), "released before the call's closing row");
}

/// a tool's held tail is released at the thread's flush
#[rt::test(paused)]
async fn a_tools_held_tail_is_released_at_the_threads_flush() {
    let h = harness();
    h.delta("call-2", "command_output", "last bytes Zq7-t").await;
    h.flush_window().await;
    assert_eq!(h.output_text("call-2"), "last bytes ", "the tail is held");
    h.ingestion.flush_thread("t1").await.unwrap();
    h.drain().await;
    assert_eq!(h.output_text("call-2"), "last bytes Zq7-t", "released, nothing lost");
}

/// a value split across two stream kinds of one call is still one value
#[rt::test(paused)]
async fn a_value_split_across_two_stream_kinds_is_one_value() {
    let h = harness();
    let call = "call-two-kinds";
    h.call(call, "item.started", "inProgress", json!({})).await;
    h.delta(call, "command_output", format!("TOKEN={}", &VALUE[..7])).await;
    h.flush_window().await;
    h.delta(call, "file_change_output", format!("{}\n", &VALUE[7..])).await;
    h.flush_window().await;
    h.call(call, "item.completed", "completed", json!({})).await;
    h.drain().await;
    assert_eq!(h.output_text(call), format!("TOKEN={SECRET_REDACTED_TEXT}\n"));
    assert!(h.never_written(&VALUE[7..]), "neither half went out in clear");
}

/// A running call's own rows land between its output chunks: OpenCode sends an `item.updated` per running frame, Codex a `patchUpdated` (file change)
/// update, Grok an `item.updated` per running `tool_call_update`, and a Claude subagent's call a `tool.progress` heartbeat (`tool_progress`, its
/// `taskId` the owning agent: the only progress ingestion writes a row for). None of them ends the stream, so none may release the held tail.
async fn running_call_rows_do_not_release_the_tail(provider: &str, item_type: &str, stream_kind: &str, progress: bool) {
    let h = harness();
    let call = format!("call-{provider}");
    let item = async |kind: &str, status: &str, data: Value| {
        h.ingest(&call, kind, json!({ "itemType": item_type, "status": status, "data": data })).await;
    };
    let running = async || item("item.updated", "inProgress", json!({ "note": "running" })).await;
    item("item.started", "inProgress", json!({})).await;
    h.delta(&call, stream_kind, format!("TOKEN={}", &VALUE[..6])).await;
    // The running row reaches the outbox at once; the chunk waits in the 250 ms buffer.
    running().await;
    if progress {
        h.ingest(&call, "tool.progress", json!({ "toolUseId": call, "toolName": "Bash", "elapsedSeconds": 1, "taskId": "agent-1" })).await;
    }
    h.flush_window().await;
    running().await;
    h.delta(&call, stream_kind, format!("{}\n", &VALUE[6..])).await;
    h.flush_window().await;
    running().await;
    item("item.completed", "completed", json!({})).await;
    h.drain().await;
    assert!(h.never_written(VALUE), "the value never went out in clear");
    assert_eq!(h.output_text(&call), format!("TOKEN={SECRET_REDACTED_TEXT}\n"));
    if progress {
        assert!(h.sink.activity_kinds().iter().any(|kind| kind == "tool.progress"), "the heartbeat row was written between the chunks");
    }
}

/// opencode: running-call rows between two chunks do not release the tail
#[rt::test(paused)]
async fn opencode_running_call_rows_do_not_release_the_tail() {
    running_call_rows_do_not_release_the_tail("opencode", "command_execution", "command_output", false).await;
}
/// codex: running-call rows between two chunks do not release the tail
#[rt::test(paused)]
async fn codex_running_call_rows_do_not_release_the_tail() {
    running_call_rows_do_not_release_the_tail("codex", "file_change", "file_change_output", false).await;
}
/// claude: running-call rows between two chunks do not release the tail
#[rt::test(paused)]
async fn claude_running_call_rows_do_not_release_the_tail() {
    running_call_rows_do_not_release_the_tail("claude", "command_execution", "command_output", true).await;
}

/// the host's teardown (a final drain) releases a held tail; an ordinary drain does not
#[rt::test(paused)]
async fn a_final_drain_releases_a_held_tail() {
    let h = harness();
    h.delta("call-t", "command_output", "end Zq7-ta").await;
    h.flush_window().await;
    h.drain().await;
    assert_eq!(h.output_text("call-t"), "end ", "a mid-turn drain is a sync point, not the stream's end");
    h.ingestion.drain(IngestionDrainOptions { final_: true, ..Default::default() }).await.unwrap();
    assert_eq!(h.output_text("call-t"), "end Zq7-ta");
}

/// a thread without a remembered value streams untouched
#[rt::test(paused)]
async fn a_thread_without_a_remembered_value_streams_untouched() {
    let h = harness();
    h.redactor.forget("t1");
    h.say(format!("x {}", &VALUE[..9])).await;
    h.turn_completed().await;
    assert_eq!(h.message_text(), format!("x {}", &VALUE[..9]));
}
