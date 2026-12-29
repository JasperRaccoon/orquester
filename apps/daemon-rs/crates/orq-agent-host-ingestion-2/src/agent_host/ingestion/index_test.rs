//! Port of apps/daemon/src/agent-host/ingestion/index.test.ts
//!
//! The stateful half: message identity and the streaming merge, the 250 ms / 8 KB batcher and every mandatory flush point, the
//! 50 ms coalescing window, and the rules that need memory across events. Every timing assertion uses the paused clock; nothing here sleeps.
use super::test_harness::{
    FakeClock, RecordedEvent, RecordingLiveness, RecordingSink, RuntimeEventOverrides, codex_phase, counter_id_gen, fold_appended,
    reset_runtime_event_counter, runtime_event_json, settle,
};
use super::*;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::create_liveness_registry;
use orq_api_agent_chat_13::api_pkg::agent_chat::{BackgroundLiveness, ThreadItem};
use std::collections::BTreeMap;

struct Harness {
    ingestion: Rc<dyn Ingestion>,
    sink: Rc<RecordingSink>,
    clock: Rc<FakeClock>,
}
impl Harness {
    async fn ingest(&self, r#type: &str, payload: Value, overrides: RuntimeEventOverrides) {
        self.ingestion.ingest(runtime_event_json(r#type, payload, overrides)).await.unwrap();
    }
    /// A `content.delta`.
    async fn delta(&self, stream_kind: &str, delta: &str, overrides: RuntimeEventOverrides) {
        self.ingest("content.delta", json!({ "streamKind": stream_kind, "delta": delta }), overrides).await;
    }
    async fn drain(&self) {
        self.ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    }
    async fn flush_thread(&self) {
        self.ingestion.flush_thread("t1").await.unwrap();
    }
    async fn advance_time(&self, ms: i64) {
        self.clock.advance(ms);
        rt::time::advance(ms as u64).await;
    }
    fn texts(&self) -> Vec<(String, String, bool)> {
        self.sink.messages().into_iter().map(|event| (event.payload.message_id, event.payload.text, event.payload.streaming)).collect()
    }
    /// Every message row's text, in order.
    fn joined(&self) -> String {
        self.sink.messages().iter().map(|event| event.payload.text.as_str()).collect()
    }
    fn of_kind(&self, kind: &str) -> Vec<RecordedEvent<ThreadActivityAppendedPayload>> {
        self.sink.activities().into_iter().filter(|event| event.payload.activity.activity_kind == kind).collect()
    }
    /// The `turn.proposed.*` rows.
    fn proposals(&self) -> Vec<Rc<ThreadActivityItem>> {
        let rows = self.sink.activities().into_iter().map(|event| event.payload.activity);
        rows.filter(|activity| activity.activity_kind.starts_with("turn.proposed")).collect()
    }
    /// One message's text as the REAL fold renders it: the bubble the user reads.
    fn folded_message_text(&self, message_id: &str) -> Option<String> {
        let state = fold_appended(&self.sink.events());
        state.items.iter().find_map(|item| match item {
            ThreadItem::Message(message) if message.id == message_id => Some(message.text.clone()),
            _ => None,
        })
    }
}

fn harness_with(configure: impl FnOnce(&mut IngestionOptions)) -> Harness {
    reset_runtime_event_counter();
    let clock = FakeClock::new(None);
    let sink = RecordingSink::new();
    let mut options = IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    };
    configure(&mut options);
    Harness { ingestion: create_ingestion(options), sink, clock }
}

fn harness() -> Harness {
    harness_with(|_| {})
}

fn none() -> RuntimeEventOverrides {
    RuntimeEventOverrides::default()
}
fn turn(turn_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { turn_id: Some(turn_id.into()), ..none() }
}
fn item(turn_id: &str, item_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { item_id: Some(item_id.into()), ..turn(turn_id) }
}
fn turnless(item_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { item_id: Some(item_id.into()), ..none() }
}
fn agent(agent_id: &str, overrides: RuntimeEventOverrides) -> RuntimeEventOverrides {
    RuntimeEventOverrides { agent_id: Some(agent_id.into()), ..overrides }
}
fn request(request_id: &str, overrides: RuntimeEventOverrides) -> RuntimeEventOverrides {
    RuntimeEventOverrides { request_id: Some(request_id.into()), ..overrides }
}

fn row(id: &str, text: &str, streaming: bool) -> (String, String, bool) {
    (id.to_owned(), text.to_owned(), streaming)
}

fn completed() -> Value {
    json!({ "state": "completed" })
}
fn approval() -> Value {
    json!({ "requestType": "command_execution_approval", "dismissible": false })
}

/// A logger and what it was told.
struct Warnings(RefCell<Vec<String>>);
impl IngestionLogger for Warnings {
    fn warn(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(message.to_owned());
    }
}
fn warnings() -> Rc<Warnings> {
    Rc::new(Warnings(RefCell::default()))
}

fn context(context: IngestionThreadContext) -> ThreadContextLookup {
    Rc::new(move |_| Ok(Some(context.clone())))
}

// message identity

/// "falls back to the turn id, then the event id"
#[rt::test(paused)]
async fn falls_back_to_the_turn_id_then_the_event_id() {
    let a = harness();
    a.delta("assistant_text", "x\n\n", turn("turn-7")).await;
    a.drain().await;
    assert_eq!(a.texts()[0].0, "assistant:turn-7");

    let b = harness();
    b.delta("assistant_text", "x\n\n", RuntimeEventOverrides { event_id: Some("ev-42".into()), ..none() }).await;
    b.drain().await;
    assert_eq!(b.texts()[0].0, "assistant:ev-42");
}

/// "a summary trace and a raw trace over one item become two reasoning messages"
#[rt::test(paused)]
async fn a_summary_trace_and_a_raw_trace_over_one_item_become_two_reasoning_messages() {
    let h = harness();
    h.delta("reasoning_summary_text", "sum", item("turn-1", "item-1")).await;
    h.delta("reasoning_text", "raw", item("turn-1", "item-1")).await;
    h.flush_thread().await;
    let ids: IndexSet<String> = h.texts().into_iter().map(|(id, ..)| id).collect();
    // Reasoning never resets the segment index on a new base key: summary -> raw -> summary must not reuse the id of the first, finished
    // block.
    assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["reasoning:summary:item-1", "reasoning:raw:item-1:segment:1"]);
}

/// "a delta carries ONLY the new text and a completion carries empty text"
#[rt::test(paused)]
async fn a_delta_carries_only_the_new_text_and_a_completion_carries_empty_text() {
    let h = harness();
    h.delta("assistant_text", "one\n\n", item("turn-1", "item-1")).await;
    h.advance_time(250).await;
    settle().await;
    h.delta("assistant_text", "two\n\n", item("turn-1", "item-1")).await;
    h.ingest("turn.completed", completed(), item("turn-1", "item-1")).await;
    h.drain().await;
    assert_eq!(
        h.texts(),
        [row("assistant:item-1", "one\n\n", true), row("assistant:item-1", "two\n\n", true), row("assistant:item-1", "", false)]
    );
}

// batching (250 ms / 8 KB)

/// "holds a partial line until the 250 ms window expires"
#[rt::test(paused)]
async fn holds_a_partial_line_until_the_250_ms_window_expires() {
    let h = harness();
    h.delta("assistant_text", "par", item("turn-1", "item-1")).await;
    h.delta("assistant_text", "tial", item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages().len(), 0, "nothing should have been written yet");
    h.advance_time(250).await;
    settle().await;
    assert_eq!(h.texts(), [row("assistant:item-1", "partial", true)]);
}

/// "delivers early on a paragraph boundary once the pacing window has passed"
#[rt::test(paused)]
async fn delivers_early_on_a_paragraph_boundary_once_the_pacing_window_has_passed() {
    let h = harness();
    h.delta("assistant_text", "one\n\n", item("turn-1", "item-1")).await;
    // First delivery is unpaced: the buffer has never delivered.
    assert_eq!(h.texts()[0].1, "one\n\n");
    h.sink.reset();
    h.delta("assistant_text", "two\n\n", item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages().len(), 0, "a second paragraph inside 250 ms stays buffered");
    h.advance_time(250).await;
    settle().await;
    assert_eq!(h.texts()[0].1, "two\n\n");
}

/// "never splits a code block: an open fence holds past the window"
#[rt::test(paused)]
async fn never_splits_a_code_block_an_open_fence_holds_past_the_window() {
    let h = harness();
    h.delta("assistant_text", "```ts\nconst a = 1;\n", item("turn-1", "item-1")).await;
    h.advance_time(250 * 4).await;
    settle().await;
    assert_eq!(h.sink.messages().len(), 0, "an unclosed fence must not be flushed");
    h.delta("assistant_text", "```\n", item("turn-1", "item-1")).await;
    h.advance_time(250).await;
    settle().await;
    assert_eq!(h.texts()[0].1, "```ts\nconst a = 1;\n```\n");
}

/// "the 8 KB valve wins over the fence rule"
#[rt::test(paused)]
async fn the_8_kb_valve_wins_over_the_fence_rule() {
    let h = harness();
    h.delta("assistant_text", "```ts\n", item("turn-1", "item-1")).await;
    h.delta("assistant_text", &"x".repeat(8192 + 1), item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages().len(), 1);
    assert!(h.texts()[0].1.len() > 8192);
}

/// "reasoning deltas are buffered on the same machinery"
#[rt::test(paused)]
async fn reasoning_deltas_are_buffered_on_the_same_machinery() {
    let h = harness();
    h.delta("reasoning_text", "thin", item("turn-1", "item-1")).await;
    h.delta("reasoning_text", "king", item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages().len(), 0);
    h.advance_time(250).await;
    settle().await;
    assert_eq!(h.texts(), [row("reasoning:raw:item-1", "thinking", true)]);
}

/// "text delivered before any timer flush keeps the stamp of its first delta"
#[rt::test(paused)]
async fn text_delivered_before_any_timer_flush_keeps_the_stamp_of_its_first_delta() {
    let h = harness();
    let at = |second: &str, item_id: &str| RuntimeEventOverrides {
        created_at: Some(format!("2026-09-21T10:00:{second}.000Z")),
        ..item("turn-1", item_id)
    };
    // An open fence is held until its item completes; the paragraph is delivered by its second delta.
    h.delta("reasoning_text", "```\ncode\n", at("00", "fence")).await;
    h.delta("command_output", "one line\n", at("01", "call")).await;
    h.ingest("item.completed", json!({ "itemType": "command_execution", "status": "completed" }), at("08", "call")).await;
    h.ingest("item.completed", json!({ "itemType": "reasoning", "status": "completed" }), at("09", "fence")).await;
    h.delta("reasoning_text", "part", at("10", "paragraph")).await;
    h.delta("reasoning_text", " one\n\n", at("12", "paragraph")).await;
    settle().await;
    let outputs: Vec<_> = h.of_kind("tool.output").iter().map(|event| event.payload.activity.created_at.clone()).collect();
    assert_eq!(outputs, ["2026-09-21T10:00:01.000Z"]);
    let mut messages = h.sink.messages();
    messages.retain(|event| !event.payload.text.is_empty());
    let stamps: Vec<_> = messages.iter().map(|event| event.occurred_at.as_str()).collect();
    assert_eq!(stamps, ["2026-09-21T10:00:00.000Z", "2026-09-21T10:00:10.000Z"]);
}

/// "a flush that finds only blank text buffered keeps it for the text that follows"
#[rt::test(paused)]
async fn a_flush_that_finds_only_blank_text_buffered_keeps_it_for_the_text_that_follows() {
    let h = harness();
    let say = async |delta: &str| {
        h.delta("assistant_text", delta, item("turn-1", "item-1")).await;
        h.advance_time(250).await;
        settle().await;
    };
    say("First paragraph.").await;
    say("\n\n").await;
    h.drain().await;
    say("Second").await;
    say(" ").await;
    // A subagent's approval delivers what the turn has buffered; the parent's message stays open.
    h.ingest("request.opened", approval(), request("req-1", agent("agent-1", turn("turn-1")))).await;
    say("paragraph.").await;
    assert_eq!(h.joined(), "First paragraph.\n\nSecond paragraph.");
}

/// "a new reasoning part index inserts the blank line that separates traces"
#[rt::test(paused)]
async fn a_new_reasoning_part_index_inserts_the_blank_line_that_separates_traces() {
    let h = harness();
    for (delta, content_index) in [("part one", 0), ("part two", 1)] {
        let payload = json!({ "streamKind": "reasoning_text", "delta": delta, "contentIndex": content_index });
        h.ingest("content.delta", payload, item("turn-1", "item-1")).await;
    }
    h.flush_thread().await;
    assert_eq!(h.joined(), "part one\n\npart two");
}

/// "command output deltas are buffered per item id "
#[rt::test(paused)]
async fn command_output_deltas_are_buffered_per_item_id() {
    let h = harness();
    h.delta("command_output", "line 1\n", item("turn-1", "call-a")).await;
    h.delta("command_output", "line 2\n", item("turn-1", "call-b")).await;
    h.advance_time(250).await;
    settle().await;
    let mut calls: Vec<Value> = h.of_kind("tool.output").iter().map(|row| row.payload.activity.payload["toolUseId"].clone()).collect();
    calls.sort_by_key(Value::to_string);
    assert_eq!(calls, ["call-a", "call-b"]);
}

// mandatory flush points

/// "request.opened flushes AND finalises before the approval row is appended"
#[rt::test(paused)]
async fn request_opened_flushes_and_finalises_before_the_approval_row_is_appended() {
    let h = harness();
    h.delta("assistant_text", "about to run", item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages().len(), 0, "buffered, not yet written");
    h.ingest("request.opened", approval(), request("req-1", item("turn-1", "item-1"))).await;
    let types: Vec<String> = h
        .sink
        .events()
        .iter()
        .map(|event| match &event.body {
            DomainEventBody::ThreadActivityAppended(payload) => payload.activity.activity_kind.clone(),
            DomainEventBody::ThreadMessageSent(payload) => format!("{}:{}", event.type_name(), payload.streaming),
            _ => format!("{}:", event.type_name()),
        })
        .collect();
    assert_eq!(types, ["thread.message-sent:true", "thread.message-sent:false", "approval.requested"]);
}

/// "a BLOCKING user-input.requested flushes; a message-mode one does not"
#[rt::test(paused)]
async fn a_blocking_user_input_requested_flushes_a_message_mode_one_does_not() {
    let blocking = harness();
    blocking.delta("assistant_text", "text", item("turn-1", "item-1")).await;
    blocking.ingest("user-input.requested", json!({ "questions": [], "dismissible": false }), item("turn-1", "item-1")).await;
    assert_eq!(blocking.sink.messages().len(), 2);

    let message = harness();
    message.delta("assistant_text", "text", item("turn-1", "item-1")).await;
    let question = json!({ "questions": [], "dismissible": true, "responseMode": "message" });
    message.ingest("user-input.requested", question, item("turn-1", "item-1")).await;
    assert_eq!(message.sink.messages().len(), 0, "a message-mode question does not block the provider, so it must not force a flush");
}

/// "a completion NEVER re-sends text that a prompt already closed"
#[rt::test(paused)]
async fn a_completion_never_re_sends_text_that_a_prompt_already_closed() {
    // A prompt can land between a text block's last delta and its completion: OpenCode on OpenRouter flushes a text part's closing snapshot
    // AFTER the tool call that follows it, so the tool's ask arrives first (fixture 05's pre-tool block). The prompt finalises the message;
    // the completion's whole-message `detail` must not then be appended as if nothing had streamed.
    let text = "Let me check the build first.";
    for (pause, payload, request_id) in
        [("request.opened", approval(), "req-1"), ("user-input.requested", json!({ "questions": [], "dismissible": false }), "req-2")]
    {
        let h = harness();
        h.delta("assistant_text", text, item("turn-1", "item-1")).await;
        h.ingest(pause, payload, request(request_id, turn("turn-1"))).await;
        h.ingest("item.completed", json!({ "itemType": "assistant_message", "detail": text }), item("turn-1", "item-1")).await;
        h.ingest("turn.completed", completed(), turn("turn-1")).await;
        h.drain().await;
        assert_eq!(h.folded_message_text("assistant:item-1").as_deref(), Some(text), "{pause}: the folded bubble holds the text exactly once");
        assert_eq!(
            h.texts(),
            [row("assistant:item-1", text, true), row("assistant:item-1", "", false)],
            "{pause}: the prompt already sent the close, so the completion writes nothing"
        );
    }
}

/// "the prompt-closed record is per turn: another turn's snapshot still stands in"
#[rt::test(paused)]
async fn the_prompt_closed_record_is_per_turn() {
    let h = harness();
    h.delta("assistant_text", "turn one", item("turn-1", "item-1")).await;
    h.ingest("request.opened", approval(), request("req-1", turn("turn-1"))).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    h.drain().await;
    h.sink.reset();
    // Same item id, a LATER turn, and no deltas: the snapshot is that turn's only text, so it must still stand in.
    h.ingest("item.completed", json!({ "itemType": "assistant_message", "detail": "turn two" }), item("turn-2", "item-1")).await;
    h.drain().await;
    assert_eq!(h.texts(), [row("assistant:item-1", "turn two", true), row("assistant:item-1", "", false)]);
}

const TEXT_ITEMS: [(&str, &str, &str); 2] =
    [("assistant_message", "assistant_text", "assistant:item-1"), ("reasoning", "reasoning_text", "reasoning:raw:item-1")];

/// "a ${itemType} that streamed only blank text takes its completion's text"
#[rt::test(paused)]
async fn an_item_that_streamed_only_blank_text_takes_its_completions_text() {
    for (item_type, stream_kind, message_id) in TEXT_ITEMS {
        for ids in [item("turn-1", "item-1"), turnless("item-1")] {
            let h = harness();
            h.delta(stream_kind, "\n", ids.clone()).await;
            h.drain().await;
            h.ingest("item.completed", json!({ "itemType": item_type, "detail": "The whole text." }), ids).await;
            h.drain().await;
            assert_eq!(h.texts(), [row(message_id, "The whole text.", true), row(message_id, "", false)]);
        }
    }
}

/// "a ${itemType} split by a prompt does not repeat its text for a blank remainder"
#[rt::test(paused)]
async fn an_item_split_by_a_prompt_does_not_repeat_its_text_for_a_blank_remainder() {
    for (item_type, stream_kind, _) in TEXT_ITEMS {
        let h = harness();
        h.delta(stream_kind, "The whole text.", item("turn-1", "item-1")).await;
        h.ingest("request.opened", approval(), request("req-1", turn("turn-1"))).await;
        h.delta(stream_kind, "\n", item("turn-1", "item-1")).await;
        h.ingest("item.completed", json!({ "itemType": item_type, "detail": "The whole text.\n" }), item("turn-1", "item-1")).await;
        h.drain().await;
        assert_eq!(h.joined(), "The whole text.");
    }
}

/// "a turnless reasoning summary that stayed blank does not repeat the raw trace"
#[rt::test(paused)]
async fn a_turnless_reasoning_summary_that_stayed_blank_does_not_repeat_the_raw_trace() {
    let h = harness();
    h.delta("reasoning_summary_text", "\n", turnless("item-1")).await;
    h.delta("reasoning_text", "The whole text.", turnless("item-1")).await;
    h.ingest("item.completed", json!({ "itemType": "reasoning", "detail": "The whole text." }), turnless("item-1")).await;
    h.drain().await;
    assert_eq!(h.joined(), "The whole text.");
}

/// "a tool item.started closes the active reasoning segment"
#[rt::test(paused)]
async fn a_tool_item_started_closes_the_active_reasoning_segment() {
    let h = harness();
    h.delta("reasoning_text", "pondering", item("turn-1", "item-1")).await;
    h.ingest("item.started", json!({ "itemType": "command_execution", "title": "ls" }), item("turn-1", "call-1")).await;
    assert_eq!(h.texts(), [row("reasoning:raw:item-1", "pondering", true), row("reasoning:raw:item-1", "", false)]);
    // Post-tool thinking opens a NEW block rather than reopening the closed one.
    h.delta("reasoning_text", "after", item("turn-1", "item-2")).await;
    h.flush_thread().await;
    assert_eq!(h.texts().last().map(|(id, ..)| id.as_str()), Some("reasoning:raw:item-2:segment:1"));
}

/// "a NON-tool item.started leaves the thinking block open"
#[rt::test(paused)]
async fn a_non_tool_item_started_leaves_the_thinking_block_open() {
    let h = harness();
    h.delta("reasoning_text", "pondering", item("turn-1", "item-1")).await;
    // `review_entered` is classified and then dropped; it produces no row, so it must not break a thinking block either.
    h.ingest("item.started", json!({ "itemType": "review_entered" }), item("turn-1", "review-1")).await;
    assert_eq!(h.sink.messages().len(), 0);
    h.delta("reasoning_text", " more", item("turn-1", "item-1")).await;
    h.flush_thread().await;
    assert_eq!(h.joined(), "pondering more");
}

/// "assistant text closes the thinking block that preceded it"
#[rt::test(paused)]
async fn assistant_text_closes_the_thinking_block_that_preceded_it() {
    let h = harness();
    h.delta("reasoning_text", "hmm", item("turn-1", "item-1")).await;
    h.delta("assistant_text", "answer", item("turn-1", "item-1")).await;
    let rows: Vec<String> = h.texts().iter().map(|(id, _, streaming)| format!("{id}/{streaming}")).collect();
    assert_eq!(rows, ["reasoning:raw:item-1/true", "reasoning:raw:item-1/false"]);
}

/// "a settled turn flushes and closes everything it opened"
#[rt::test(paused)]
async fn a_settled_turn_flushes_and_closes_everything_it_opened() {
    let h = harness();
    h.delta("assistant_text", "trailing", item("turn-1", "item-1")).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    let order: Vec<String> = h
        .sink
        .events()
        .iter()
        .map(|event| match event.as_message_sent() {
            Some(message) => format!("{}:{}", event.type_name(), message.payload.streaming),
            None => event.type_name().to_owned(),
        })
        .collect();
    assert_eq!(order, ["thread.message-sent:true", "thread.message-sent:false", "thread.session-set"]);
    let session = &h.sink.of_type(DomainEvent::as_session_set)[0].payload.session;
    assert_eq!(session.active_turn_id, None, "the text must land before the status change that settles the turn");
}

// item.updated coalescing (50 ms window)

async fn update(h: &Harness, item_id: &str, turn_id: &str, detail: &str) {
    let payload = json!({ "itemType": "command_execution", "status": "inProgress", "detail": detail });
    h.ingest("item.updated", payload, item(turn_id, item_id)).await;
}

/// "collapses a burst for one call to the latest row"
#[rt::test(paused)]
async fn collapses_a_burst_for_one_call_to_the_latest_row() {
    let h = harness();
    for detail in ["a", "b", "c"] {
        update(&h, "call-1", "turn-1", detail).await;
    }
    assert_eq!(h.sink.activities().len(), 0, "the window is still open");
    h.advance_time(50).await;
    settle().await;
    let rows = h.of_kind("tool.updated");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload.activity.payload["detail"], "c");
}

/// "coalesces per turn, not per thread"
#[rt::test(paused)]
async fn coalesces_per_turn_not_per_thread() {
    let h = harness();
    update(&h, "call-1", "turn-1", "a").await;
    update(&h, "call-1", "turn-2", "b").await;
    h.advance_time(50).await;
    settle().await;
    assert_eq!(h.of_kind("tool.updated").len(), 2);
}

/// "a call with no stable id passes through unchanged"
#[rt::test(paused)]
async fn a_call_with_no_stable_id_passes_through_unchanged() {
    let h = harness();
    for detail in ["a", "b"] {
        h.ingest("item.updated", json!({ "itemType": "command_execution", "detail": detail }), turn("turn-1")).await;
    }
    h.advance_time(50).await;
    settle().await;
    assert_eq!(h.of_kind("tool.updated").len(), 2);
}

/// "any non-update event closes the window immediately, so ordering is preserved"
#[rt::test(paused)]
async fn any_non_update_event_closes_the_window_immediately() {
    let h = harness();
    update(&h, "call-1", "turn-1", "a").await;
    update(&h, "call-1", "turn-1", "b").await;
    h.ingest("item.completed", json!({ "itemType": "command_execution", "status": "completed" }), item("turn-1", "call-1")).await;
    assert_eq!(h.sink.activity_kinds(), ["tool.updated", "tool.completed"]);
}

/// "512 pending rows close the window early"
#[rt::test(paused)]
async fn pending_rows_512_close_the_window_early() {
    let h = harness();
    for i in 0..512 {
        update(&h, &format!("call-{i}"), "turn-1", "x").await;
    }
    assert_eq!(h.of_kind("tool.updated").len(), 512, "the cap must flush without waiting for the timer");
}

/// "drain flushes a window that has not expired"
#[rt::test(paused)]
async fn drain_flushes_a_window_that_has_not_expired() {
    let h = harness();
    update(&h, "call-1", "turn-1", "a").await;
    assert_eq!(h.sink.activities().len(), 0);
    h.drain().await;
    assert_eq!(h.of_kind("tool.updated").len(), 1);
}

// the badge fields (reasoningKind / messageKind)

/// "${streamKind} -> reasoningKind ${expected}"
#[rt::test(paused)]
async fn a_reasoning_stream_kind_names_the_reasoning_kind() {
    for (stream_kind, expected) in [("reasoning_text", ThreadReasoningKind::Text), ("reasoning_summary_text", ThreadReasoningKind::Summary)] {
        let h = harness();
        h.delta(stream_kind, "thinking", item("turn-1", "item-1")).await;
        h.flush_thread().await;
        let rows = h.sink.messages();
        assert!(rows.len() >= 2, "a delta and a completion");
        for row in rows {
            assert_eq!(row.payload.role, ThreadMessageRole::Reasoning);
            assert_eq!(row.payload.reasoning_kind, Some(expected), "every row must carry the badge");
            assert_eq!(row.payload.message_kind, None, "messageKind is assistant-only");
        }
    }
}

/// "a whole-block reasoning snapshot carries NO reasoningKind"
#[rt::test(paused)]
async fn a_whole_block_reasoning_snapshot_carries_no_reasoning_kind() {
    let h = harness();
    h.ingest("item.completed", json!({ "itemType": "reasoning", "detail": "I thought about it" }), item("turn-1", "item-1")).await;
    h.drain().await;
    // The stream kind was never observed, so the row renders without a badge rather than guessing.
    assert_eq!(h.joined(), "I thought about it");
    assert!(h.sink.messages().iter().all(|row| row.payload.reasoning_kind.is_none()));
}

/// "the phase stamps a message that ALREADY started streaming"
#[rt::test(paused)]
async fn the_phase_stamps_a_message_that_already_started_streaming() {
    let h = harness();
    h.delta("assistant_text", "I'll read the file next.\n\n", item("turn-1", "item-1")).await;
    assert_eq!(h.sink.messages()[0].payload.message_kind, Some(ThreadMessageKind::Answer), "not known yet");
    h.sink.reset();
    h.ingest("item.completed", codex_phase("commentary"), item("turn-1", "item-1")).await;
    h.drain().await;
    let rows = h.sink.messages();
    assert!(!rows.is_empty());
    for row in rows {
        assert_eq!(row.payload.message_kind, Some(ThreadMessageKind::Commentary));
    }
}

/// "a settled turn, or a completed item of no turn, forgets the remembered phases"
#[rt::test(paused)]
async fn a_settled_turn_or_a_completed_item_of_no_turn_forgets_the_remembered_phases() {
    let h = harness();
    h.ingest("item.started", codex_phase("commentary"), item("turn-1", "item-1")).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    h.ingest("item.started", codex_phase("commentary"), turnless("item-2")).await;
    h.ingest("item.completed", codex_phase("commentary"), turnless("item-2")).await;
    h.delta("assistant_text", "fresh", item("turn-2", "item-1")).await;
    h.delta("assistant_text", "fresh", turnless("item-2")).await;
    h.drain().await;
    let kinds: Vec<_> = h.sink.messages().into_iter().map(|row| (row.payload.message_id, row.payload.message_kind)).collect();
    let answer = Some(ThreadMessageKind::Answer);
    assert_eq!(kinds, [("assistant:item-1".to_owned(), answer), ("assistant:item-2".to_owned(), answer)]);
}

/// "a dead session forgets the remembered phases"
#[rt::test(paused)]
async fn a_dead_session_forgets_the_remembered_phases() {
    let h = harness();
    h.ingest("item.started", codex_phase("commentary"), item("turn-1", "item-1")).await;
    h.ingest("session.exited", json!({ "recoverable": true, "exitKind": "graceful" }), none()).await;
    h.sink.reset();
    h.delta("assistant_text", "fresh", item("turn-2", "item-1")).await;
    h.flush_thread().await;
    let rows = h.sink.messages();
    let fresh = rows.iter().find(|row| row.payload.text == "fresh").unwrap();
    assert_eq!(fresh.payload.message_kind, Some(ThreadMessageKind::Answer));
}

// account events are provider-snapshot facts

/// "writes nothing to the thread and hands them to the host instead"
#[rt::test(paused)]
async fn account_events_write_nothing_and_are_handed_to_the_host() {
    let routed: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = routed.clone();
    let h = harness_with(|options| {
        options.on_account_event = Some(Rc::new(move |event| {
            seen.borrow_mut().push(event.event_type().to_string());
            Ok(())
        }));
    });
    h.ingest("auth.status", json!({ "isAuthenticating": true }), none()).await;
    let limits = json!({ "limits": { "windows": [{ "id": "5h", "kind": "session", "label": "5 hours", "usedPercent": 42 }] } });
    h.ingest("account.rate-limits.updated", limits, none()).await;
    h.drain().await;
    assert_eq!(h.sink.events().len(), 0, "neither event is a thread fact");
    assert_eq!(*routed.borrow(), ["auth.status", "account.rate-limits.updated"]);
}

/// "a throwing host hook never escapes ingest"
#[rt::test(paused)]
async fn a_throwing_host_hook_never_escapes_ingest() {
    let warnings = warnings();
    let h = harness_with(|options| {
        options.on_account_event = Some(Rc::new(|_| Err(rt::Error::new("registry exploded"))));
        options.logger = Some(warnings.clone());
    });
    h.ingest("auth.status", json!({}), none()).await;
    h.drain().await;
    assert_eq!(*warnings.0.borrow(), ["agent-chat/ingestion: onAccountEvent failed"]);
}

// integration with the real slimmer

/// "a tool.updated row reaches the log slimmed, the completion in full"
#[rt::test(paused)]
async fn a_tool_updated_row_reaches_the_log_slimmed_the_completion_in_full() {
    let h = harness();
    let data = json!({ "item": { "command": "pnpm test", "aggregatedOutput": "noise line\n".repeat(4000) } });
    h.ingest("item.updated", json!({ "itemType": "command_execution", "data": data }), item("turn-1", "call-1")).await;
    let done = json!({ "itemType": "command_execution", "status": "completed", "data": data });
    h.ingest("item.completed", done, item("turn-1", "call-1")).await;
    h.drain().await;
    let rows = h.sink.activities();
    let [updated, completed] = &rows[..] else { panic!("two rows, not {}", rows.len()) };
    let updated = &updated.payload.activity.payload;
    let updated_len = rt::json::stringify(updated).len();
    let completed_len = rt::json::stringify(&completed.payload.activity.payload).len();
    assert!(updated_len < 2_000, "the streaming update must not persist the whole output (was {updated_len} bytes)");
    assert!(completed_len > 40_000, "the completion is what a 'load full output' fetch reads, so it keeps everything");
    // The fields the roster fold and the presentation resolver read survive.
    assert_eq!(updated["toolUseId"], "call-1");
    assert_eq!(updated["itemType"], "command_execution");
}

// the provider title rule

/// "retitles an auto-generated thread"
#[rt::test(paused)]
async fn retitles_an_auto_generated_thread() {
    let h = harness();
    h.ingest("thread.metadata.updated", json!({ "name": "Fix the parser" }), none()).await;
    h.drain().await;
    let expected = ThreadMetaUpdatedPayload { title: Some("Fix the parser".into()), ..Default::default() };
    assert_eq!(h.sink.of_type(DomainEvent::as_meta_updated)[0].payload, expected);
}

/// "NEVER overwrites a manual rename"
#[rt::test(paused)]
async fn never_overwrites_a_manual_rename() {
    let h = harness_with(|options| {
        options.thread_context = Some(context(IngestionThreadContext { title_manual: true, ..Default::default() }));
    });
    h.ingest("thread.metadata.updated", json!({ "name": "Provider guess" }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.of_type(DomainEvent::as_meta_updated).len(), 0);
}

/// "an empty name is not a rename"
#[rt::test(paused)]
async fn an_empty_name_is_not_a_rename() {
    let h = harness();
    h.ingest("thread.metadata.updated", json!({ "name": "   " }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.of_type(DomainEvent::as_meta_updated).len(), 0);
}

// background liveness is fed on every task transition

/// "tracks live work until completion or session exit"
#[rt::test(paused)]
async fn tracks_live_work_until_completion_or_session_exit() {
    let liveness = create_liveness_registry(Default::default());
    let h = harness_with(|options| options.liveness = liveness.clone());
    let working = Some(BackgroundLiveness::Working);
    for (r#type, payload, live) in [
        ("task.started", json!({ "taskId": "task-1", "taskType": "subagent" }), working),
        ("task.updated", json!({ "taskId": "task-1", "status": "idle" }), None),
        ("task.progress", json!({ "taskId": "task-1", "taskType": "subagent", "description": "working", "status": "running" }), working),
        ("task.completed", json!({ "taskId": "task-1", "status": "completed" }), None),
        ("task.started", json!({ "taskId": "task-2", "taskType": "subagent" }), working),
        ("session.exited", json!({ "recoverable": false, "exitKind": "graceful" }), None),
    ] {
        h.ingest(r#type, payload, none()).await;
        assert_eq!(liveness.liveness("t1"), live, "after {type}");
    }
}

/// "remembers a task description so the completion row is titled"
#[rt::test(paused)]
async fn remembers_a_task_description_so_the_completion_row_is_titled() {
    let h = harness();
    h.ingest("task.started", json!({ "taskId": "task-1", "description": "Audit the fold" }), none()).await;
    h.ingest("task.completed", json!({ "taskId": "task-1", "status": "completed" }), none()).await;
    h.drain().await;
    assert_eq!(h.of_kind("task.completed")[0].payload.activity.payload["title"], "Audit the fold");
}

// session status

/// "dedupes an unchanged status, so Claude's 3-per-turn status frames write one row"
#[rt::test(paused)]
async fn dedupes_an_unchanged_status() {
    let h = harness();
    for _ in 0..3 {
        h.ingest("session.state.changed", json!({ "state": "running" }), turn("turn-1")).await;
    }
    h.drain().await;
    assert_eq!(h.sink.of_type(DomainEvent::as_session_set).len(), 1);
}

/// "runtime.error writes BOTH a session-set and an activity row"
#[rt::test(paused)]
async fn runtime_error_writes_both_a_session_set_and_an_activity_row() {
    let h = harness();
    h.ingest("runtime.error", json!({ "message": "provider died", "class": "provider_error" }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.of_type(DomainEvent::as_session_set)[0].payload.session.status, ThreadSessionStatus::Error);
    assert_eq!(h.of_kind("runtime.error").len(), 1);
}

/// "session.exited flushes buffered text before the stop and forgets the turn state"
#[rt::test(paused)]
async fn session_exited_flushes_buffered_text_before_the_stop_and_forgets_the_turn_state() {
    let h = harness();
    h.delta("assistant_text", "half a thought", item("turn-1", "item-1")).await;
    h.ingest("session.exited", json!({ "recoverable": false, "exitKind": "error", "reason": "exit 1" }), none()).await;
    assert_eq!(h.sink.types(), ["thread.message-sent", "thread.message-sent", "thread.session-set"]);
    h.sink.reset();
    // Nothing is left buffered for the dead session.
    h.drain().await;
    assert_eq!(h.sink.events().len(), 0);
}

fn session(status: ThreadSessionStatus, active_turn_id: Option<&str>) -> ThreadSessionState {
    ThreadSessionState { active_turn_id: active_turn_id.map(str::to_owned), ..ThreadSessionState::new(status) }
}

/// "the head SEEDS the session state, so a restart keeps the active turn"
#[rt::test(paused)]
async fn the_head_seeds_the_session_state_so_a_restart_keeps_the_active_turn() {
    let seed = session(ThreadSessionStatus::Running, Some("turn-restored"));
    let h = harness_with(|options| {
        options.thread_context = Some(context(IngestionThreadContext { session: Some(seed), ..Default::default() }));
    });
    h.ingest("thread.started", json!({ "providerThreadId": "p1" }), none()).await;
    h.drain().await;
    let session = &h.sink.of_type(DomainEvent::as_session_set)[0].payload.session;
    assert_eq!(session.status, ThreadSessionStatus::Running);
    assert_eq!(session.active_turn_id.as_deref(), Some("turn-restored"));
}

/// "after seeding, ingestion's own memory wins over a head the orchestrator has not applied yet"
#[rt::test(paused)]
async fn after_seeding_ingestions_own_memory_wins_over_a_stale_head() {
    // The head is written FROM these events. Re-reading a stale one per event would map the next session frame to `ready` and drop the
    // active turn.
    let seed = session(ThreadSessionStatus::Idle, None);
    let h = harness_with(|options| {
        options.thread_context = Some(context(IngestionThreadContext { session: Some(seed), ..Default::default() }));
    });
    h.ingest("turn.started", json!({}), turn("turn-9")).await;
    h.ingest("session.started", json!({}), none()).await;
    h.drain().await;
    let sessions: Vec<_> = h.sink.of_type(DomainEvent::as_session_set).into_iter().map(|event| event.payload.session).collect();
    assert_eq!(sessions, [session(ThreadSessionStatus::Running, Some("turn-9"))]);
}

// proposals (plan buffer)

/// "buffers turn.proposed deltas onto one stable row and completes it"
#[rt::test(paused)]
async fn buffers_proposed_deltas_onto_one_stable_row_and_completes_it() {
    let h = harness();
    h.ingest("turn.proposed.delta", json!({ "delta": "# Plan\n" }), turn("turn-1")).await;
    h.ingest("turn.proposed.delta", json!({ "delta": "- step one\n" }), turn("turn-1")).await;
    h.ingest("turn.proposed.completed", json!({ "planMarkdown": "ignored" }), turn("turn-1")).await;
    h.drain().await;
    let rows = h.proposals();
    let ids: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids.len(), 1, "one stable id, so the card is replaced rather than appended to");
    let last = rows.last().unwrap();
    assert_eq!(last.activity_kind, "turn.proposed.completed");
    assert_eq!(last.payload["planMarkdown"], "# Plan\n- step one\n");
}

/// "plan deltas are BATCHED: a token-by-token plan is not one row per token"
#[rt::test(paused)]
async fn plan_deltas_are_batched() {
    let h = harness();
    for i in 0..40 {
        h.ingest("turn.proposed.delta", json!({ "delta": format!("w{i} ") }), turn("turn-1")).await;
        h.advance_time(5).await;
        settle().await;
    }
    h.drain().await;
    let rows = h.proposals();
    assert!(rows.len() <= 4, "40 plan tokens became {} rows", rows.len());
    // Every row is the whole accumulation so far, under one stable id.
    assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<HashSet<_>>().len(), 1);
    assert!(rows.last().unwrap().payload["planMarkdown"].as_str().unwrap().ends_with("w39 "));
}

/// "plan_text content deltas feed the same buffer"
#[rt::test(paused)]
async fn plan_text_content_deltas_feed_the_same_buffer() {
    let h = harness();
    h.delta("plan_text", "from content", turn("turn-1")).await;
    h.ingest("turn.proposed.completed", json!({ "planMarkdown": "" }), turn("turn-1")).await;
    h.drain().await;
    assert_eq!(h.sink.activities().last().unwrap().payload.activity.payload["planMarkdown"], "from content");
}

/// "the completion's markdown stands in when nothing was streamed"
#[rt::test(paused)]
async fn the_completions_markdown_stands_in_when_nothing_was_streamed() {
    let h = harness();
    h.ingest("turn.proposed.completed", json!({ "planMarkdown": "# Whole plan" }), turn("t")).await;
    h.drain().await;
    assert_eq!(h.sink.activities()[0].payload.activity.payload["planMarkdown"], "# Whole plan");
}

// the placeholder checkpoint

fn resolving(answer: Option<PlaceholderCheckpoint>) -> Harness {
    harness_with(|options| options.placeholder_checkpoint = Some(Rc::new(move |_| Ok(answer))))
}

/// "emits thread.turn-diff-completed when the host resolves a turn count"
#[rt::test(paused)]
async fn emits_turn_diff_completed_when_the_host_resolves_a_turn_count() {
    let h = resolving(Some(PlaceholderCheckpoint { turn_count: 4 }));
    let overrides = RuntimeEventOverrides { event_id: Some("ev-9".into()), ..item("turn-1", "item-1") };
    h.ingest("turn.diff.updated", json!({ "unifiedDiff": "diff" }), overrides).await;
    h.drain().await;
    let event = &h.sink.of_type(DomainEvent::as_turn_diff_completed)[0];
    assert_eq!(event.payload.turn_count, 4);
    assert_eq!(event.payload.status, CheckpointStatus::Missing);
    assert_eq!(event.payload.r#ref, "provider-diff:ev-9");
    assert_eq!(event.payload.files, []);
}

/// "emits nothing when the host declines, and nothing when no hook is wired"
#[rt::test(paused)]
async fn emits_no_placeholder_when_the_host_declines_or_no_hook_is_wired() {
    for h in [resolving(None), harness()] {
        h.ingest("turn.diff.updated", json!({ "unifiedDiff": "d" }), turn("turn-1")).await;
        h.drain().await;
        assert_eq!(h.sink.events().len(), 0);
    }
}

// regressions

/// "the placeholder checkpoint never synthesises an assistantMessageId"
#[rt::test(paused)]
async fn the_placeholder_checkpoint_never_synthesises_an_assistant_message_id() {
    let h = resolving(Some(PlaceholderCheckpoint { turn_count: 4 }));
    // The `itemId` on a turn.diff.updated frame names the DIFF item, so `assistant:<itemId>` would name a message that never exists.
    h.ingest("turn.diff.updated", json!({ "unifiedDiff": "d" }), item("turn-1", "diff-item-1")).await;
    h.drain().await;
    assert_eq!(h.sink.of_type(DomainEvent::as_turn_diff_completed)[0].payload.assistant_message_id, None);
}

/// "it DOES carry the turn's real anchor when one is open"
#[rt::test(paused)]
async fn the_placeholder_checkpoint_carries_the_turns_real_anchor_when_one_is_open() {
    let h = resolving(Some(PlaceholderCheckpoint { turn_count: 4 }));
    h.delta("assistant_text", "hi", item("turn-1", "msg-1")).await;
    h.ingest("turn.diff.updated", json!({ "unifiedDiff": "d" }), item("turn-1", "diff-item-1")).await;
    h.drain().await;
    let event = &h.sink.of_type(DomainEvent::as_turn_diff_completed)[0];
    assert_eq!(event.payload.assistant_message_id.as_deref(), Some("assistant:msg-1"));
}

/// "reasoning with NO turn id is buffered, not silently discarded"
#[rt::test(paused)]
async fn reasoning_with_no_turn_id_is_buffered_not_silently_discarded() {
    let h = harness();
    // grok streams reasoning before `turn.started`; T3 drops it, this host does not.
    h.delta("reasoning_summary_text", "early thought", turnless("item-1")).await;
    h.flush_thread().await;
    assert_eq!(h.texts(), [row("reasoning:summary:item-1", "early thought", true), row("reasoning:summary:item-1", "", false)]);
    assert_eq!(h.sink.messages()[0].payload.turn_id, None);
    assert_eq!(h.sink.messages()[0].payload.reasoning_kind, Some(ThreadReasoningKind::Summary));
}

/// "a proposal streamed by a subagent keeps its agentId"
#[rt::test(paused)]
async fn a_proposal_streamed_by_a_subagent_keeps_its_agent_id() {
    let h = harness();
    h.ingest("turn.proposed.delta", json!({ "delta": "# Plan\n" }), agent("agent-7", turn("turn-1"))).await;
    // The completion arrives WITHOUT an agentId; the buffer remembers it.
    h.ingest("turn.proposed.completed", json!({ "planMarkdown": "" }), turn("turn-1")).await;
    h.drain().await;
    let rows = h.proposals();
    assert!(!rows.is_empty());
    for row in rows {
        assert_eq!(row.agent_id.as_deref(), Some("agent-7"));
    }
}

/// "both output streams of ONE item share one buffer and one row"
#[rt::test(paused)]
async fn both_output_streams_of_one_item_share_one_buffer_and_one_row() {
    let h = harness();
    h.delta("command_output", "a", item("turn-1", "call-1")).await;
    h.delta("file_change_output", "b", item("turn-1", "call-1")).await;
    h.advance_time(250).await;
    settle().await;
    let rows = h.of_kind("tool.output");
    assert_eq!(rows.len(), 1, "keyed by item id, not by streamKind + item id");
    assert_eq!(rows[0].payload.activity.payload["delta"], "ab");
}

/// "every event is stamped with the thread's adapterKey"
#[rt::test(paused)]
async fn every_event_is_stamped_with_the_threads_adapter_key() {
    let h = harness_with(|options| {
        options.thread_context = Some(context(IngestionThreadContext { adapter: Some(AgentAdapterId::Codex), ..Default::default() }));
    });
    h.ingest("runtime.warning", json!({ "message": "hi" }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.events()[0].metadata.adapter_key.as_deref(), Some("codex"));
}

/// "no adapter in context leaves adapterKey absent"
#[rt::test(paused)]
async fn no_adapter_in_context_leaves_adapter_key_absent() {
    let h = harness();
    h.ingest("runtime.warning", json!({ "message": "hi" }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.events()[0].metadata.adapter_key, None);
}

/// "forgetting a deleted thread clears live work and drops buffered text before a later drain"
#[rt::test(paused)]
async fn forgetting_a_deleted_thread_clears_live_work_and_drops_buffered_text() {
    let liveness = create_liveness_registry(Default::default());
    let h = harness_with(|options| options.liveness = liveness.clone());
    h.ingest("task.started", json!({ "taskId": "task-1", "taskType": "subagent" }), none()).await;
    assert_eq!(liveness.liveness("t1"), Some(BackgroundLiveness::Working));
    h.delta("assistant_text", "x", item("turn-1", "item-1")).await;
    h.ingestion.forget("t1").await.unwrap();
    assert_eq!(liveness.liveness("t1"), None);
    h.sink.reset();
    // The buffered text is DROPPED, not flushed: the thread's log is gone.
    h.drain().await;
    assert_eq!(h.sink.events().len(), 0);
    // Forgetting a thread ingestion never saw is a no-op.
    h.ingestion.forget("never-seen").await.unwrap();
}

/// "a settled turn releases `projected`, so a later bare completion is inert"
#[rt::test(paused)]
async fn a_settled_turn_releases_projected_so_a_later_bare_completion_is_inert() {
    let h = harness();
    h.delta("assistant_text", "turn one", item("turn-1", "item-1")).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    h.drain().await;
    h.sink.reset();
    // A provider that re-uses the item id in a LATER turn and completes it with no text: were `projected` still holding `assistant:item-1`
    // from turn one, a ghost empty assistant bubble would be written. It must be recognised as "nothing to complete".
    h.ingest("item.completed", json!({ "itemType": "assistant_message" }), item("turn-2", "item-1")).await;
    h.drain().await;
    assert_eq!(h.texts(), []);
}

// robustness (never throws on a provider event)

/// "an event with no thread id is logged and dropped, never thrown"
#[rt::test(paused)]
async fn an_event_with_no_thread_id_is_logged_and_dropped() {
    let warnings = warnings();
    let h = harness_with(|options| options.logger = Some(warnings.clone()));
    h.ingest("session.started", json!({}), RuntimeEventOverrides { thread_id: Some(String::new()), ..none() }).await;
    assert_eq!(h.sink.events().len(), 0);
    assert_eq!(*warnings.0.borrow(), ["agent-chat/ingestion: unusable runtime event"]);
}

/// "a failing sink never escapes ingest"
#[rt::test(paused)]
async fn a_failing_sink_never_escapes_ingest() {
    let warnings = warnings();
    let h = harness_with(|options| {
        options.sink = Rc::new(|_, _| Box::pin(async { Err(rt::Error::new("disk full")) }));
        options.logger = Some(warnings.clone());
    });
    h.ingest("runtime.warning", json!({ "message": "hi" }), turn("turn-1")).await;
    h.drain().await;
    assert_eq!(*warnings.0.borrow(), ["agent-chat/ingestion: sink failed"]);
}

// tool output at item completion

/// "flushes a trailing tool-output chunk at item completion"
#[rt::test(paused)]
async fn flushes_a_trailing_tool_output_chunk_at_item_completion() {
    let h = harness();
    let started = json!({ "itemType": "command_execution", "status": "inProgress", "title": "ls" });
    h.ingest("item.started", started, item("turn-1", "item-1")).await;
    // Below both batching thresholds, so nothing has been emitted yet.
    h.delta("command_output", "one line\n", item("turn-1", "item-1")).await;
    assert_eq!(h.of_kind("tool.output").len(), 0, "still buffered");

    let done = json!({ "itemType": "command_execution", "status": "completed", "title": "ls" });
    h.ingest("item.completed", done, item("turn-1", "item-1")).await;
    settle().await;

    let outputs = h.of_kind("tool.output");
    assert_eq!(outputs.len(), 1, "item completion preserves the trailing output chunk");
    assert_eq!(outputs[0].payload.activity.payload["delta"], "one line\n");
}

// agent-owned message segments

/// The runtime sequence one nested Claude `assistant` frame produces.
async fn nested_block(h: &Harness, item_type: &str, stream_kind: &str, text: &str, envelope: RuntimeEventOverrides) {
    h.ingest("item.started", json!({ "itemType": item_type, "status": "inProgress" }), envelope.clone()).await;
    h.delta(stream_kind, text, envelope.clone()).await;
    h.ingest("item.completed", json!({ "itemType": item_type, "status": "completed" }), envelope).await;
}

/// "a subagent's text and thinking never open, close or join the parent's segments"
#[rt::test(paused)]
async fn a_subagents_text_and_thinking_never_touch_the_parents_segments() {
    let h = harness();
    h.ingest("turn.started", json!({}), turn("turn-1")).await;
    // The parent starts thinking.
    h.delta("reasoning_summary_text", "Parent thinking", item("turn-1", "p-reason")).await;
    // Its subagent reports: thinking first, then prose. Both are complete blocks forwarded on the parent's stream.
    nested_block(&h, "reasoning", "reasoning_summary_text", "Agent thinking", agent("task-1", item("turn-1", "a-reason"))).await;
    nested_block(&h, "assistant_message", "assistant_text", "Agent says", agent("task-1", item("turn-1", "a-msg"))).await;
    // The parent picks its own thinking back up: the agent must not have ended the block ("visible text ends the thinking block" is the
    // PARENT's rule about the parent's own text).
    h.delta("reasoning_summary_text", " continues", item("turn-1", "p-reason")).await;
    h.delta("assistant_text", "Parent answer", item("turn-1", "p-msg")).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    settle().await;

    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut owners: BTreeMap<String, Option<String>> = BTreeMap::new();
    for ThreadMessageSentPayload { message_id, text, streaming, agent_id, .. } in h.sink.messages().into_iter().map(|event| event.payload) {
        owners.insert(message_id.clone(), agent_id);
        if streaming {
            texts.entry(message_id).or_default().push_str(&text);
        }
    }
    let owned_by = |owner: Option<&str>| -> Vec<(&str, &str)> {
        texts.iter().filter(|(id, _)| owners[*id].as_deref() == owner).map(|(id, text)| (id.as_str(), text.as_str())).collect()
    };

    let parents = owned_by(None);
    let parent_reasoning: Vec<&str> = parents.iter().map(|(_, text)| *text).filter(|text| text.contains("Parent thinking")).collect();
    assert_eq!(parent_reasoning, ["Parent thinking continues"], "the parent's thinking is ONE block, not two");

    let agent_messages = owned_by(Some("task-1"));
    let mut agent_texts: Vec<&str> = agent_messages.iter().map(|(_, text)| *text).collect();
    agent_texts.sort_unstable();
    assert_eq!(agent_texts, ["Agent says", "Agent thinking"], "the agent's two blocks are two rows, each carrying its own text");
    for (id, _) in agent_messages {
        let rows: Vec<_> = h.sink.messages().into_iter().filter(|event| event.payload.message_id == id).collect();
        assert!(!rows.is_empty());
        // Delta, completion and close alike.
        assert!(rows.iter().all(|row| row.payload.agent_id.as_deref() == Some("task-1")), "every row of an agent-owned message carries it");
        assert!(rows.iter().any(|row| !row.payload.streaming), "and each of them is closed");
    }
    assert_eq!(parents.iter().filter(|(_, text)| *text == "Parent answer").count(), 1, "the parent's own answer is its own row");
}

/// "an agent-owned message never takes the id of a parent message of the same turn"
#[rt::test(paused)]
async fn an_agent_owned_message_never_takes_the_id_of_a_parent_message_of_the_same_turn() {
    let h = harness();
    h.ingest("turn.started", json!({}), turn("turn-1")).await;
    // Neither delta names an item, so both fall back to the turn id for their base key: the one shape where the two could collide.
    h.delta("assistant_text", "parent", turn("turn-1")).await;
    h.delta("assistant_text", "agent", agent("task-1", turn("turn-1"))).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    settle().await;

    let ids_of = |owner: Option<&str>| -> IndexSet<String> {
        let messages = h.sink.messages().into_iter().map(|event| event.payload);
        messages.filter(|message| message.agent_id.as_deref() == owner).map(|message| message.message_id).collect()
    };
    let (parent_ids, agent_ids) = (ids_of(None), ids_of(Some("task-1")));
    assert_eq!(parent_ids.len(), 1);
    assert_eq!(agent_ids.len(), 1);
    assert_ne!(parent_ids[0], agent_ids[0], "two owners, two messages");
}

/// "a turn end closes an agent's open segment too"
#[rt::test(paused)]
async fn a_turn_end_closes_an_agents_open_segment_too() {
    let h = harness();
    h.ingest("turn.started", json!({}), turn("turn-1")).await;
    h.delta("assistant_text", "half a thought", agent("task-1", item("turn-1", "a-msg"))).await;
    h.ingest("turn.completed", completed(), turn("turn-1")).await;
    settle().await;
    let closes = h.sink.messages().into_iter().filter(|event| !event.payload.streaming && event.payload.agent_id.as_deref() == Some("task-1"));
    assert_eq!(closes.count(), 1, "no agent row is left streaming after its turn ended");
}

/// "a turnless agent ${itemType} settles on its own item.completed"
///
/// A background subagent reports between parent turns: its nested blocks arrive with NO turn. No turn end will ever close them, so each must
/// settle on its own completion.
#[rt::test(paused)]
async fn a_turnless_agent_block_settles_on_its_own_item_completed() {
    for (item_type, stream_kind, message_id) in [
        ("assistant_message", "assistant_text", "assistant:agent:task-1:a-msg"),
        ("reasoning", "reasoning_summary_text", "reasoning:summary:agent:task-1:a-msg"),
    ] {
        let h = harness();
        nested_block(&h, item_type, stream_kind, "Surveyed the packages", agent("task-1", turnless("a-msg"))).await;
        settle().await;
        let rows: Vec<_> = h
            .sink
            .messages()
            .into_iter()
            .map(|event| event.payload)
            .map(|message| (message.message_id, message.text, message.streaming, message.turn_id, message.agent_id))
            .collect();
        let expected = |text: &str, streaming| (message_id.to_owned(), text.to_owned(), streaming, None, Some("task-1".to_owned()));
        assert_eq!(
            rows,
            [expected("Surveyed the packages", true), expected("", false)],
            "the block is written and closed, owned and turnless"
        );
        // Settled means forgotten: a session exit has nothing left to close.
        h.ingest("session.exited", json!({ "exitKind": "graceful", "recoverable": true }), none()).await;
        settle().await;
        assert_eq!(h.sink.messages().len(), 2);
    }
}

/// "a turnless completion settles only the message its own deltas opened"
#[rt::test(paused)]
async fn a_turnless_completion_settles_only_the_message_its_own_deltas_opened() {
    let h = harness();
    h.delta("assistant_text", "still going", agent("task-1", turnless("other"))).await;
    // An unrelated completion must not close the block that is already open.
    let done = json!({ "itemType": "assistant_message", "status": "completed" });
    h.ingest("item.completed", done, agent("task-1", turnless("never-streamed"))).await;
    h.drain().await;
    let rows: Vec<_> = h.texts().into_iter().map(|(id, _, streaming)| (id, streaming)).collect();
    assert_eq!(rows, [("assistant:agent:task-1:other".to_owned(), true)]);
}

/// "a turnless owned command output is a turnless owned tool.output row (lock)"
#[rt::test(paused)]
async fn a_turnless_owned_command_output_is_a_turnless_owned_tool_output_row() {
    let h = harness();
    let call = agent("task-1", turnless("toolu_Y"));
    h.delta("command_output", "a.txt\n", call.clone()).await;
    let done = json!({ "itemType": "command_execution", "status": "completed", "title": "Bash", "agentId": "task-1" });
    h.ingest("item.completed", done, call).await;
    settle().await;
    let rows = h.of_kind("tool.output");
    assert_eq!(rows.len(), 1);
    let activity = &rows[0].payload.activity;
    assert_eq!(activity.turn_id, None);
    assert_eq!(activity.agent_id.as_deref(), Some("task-1"));
    assert_eq!(activity.payload, json!({ "toolUseId": "toolu_Y", "streamKind": "command_output", "delta": "a.txt\n" }));
}

// What the TS suite leaves to the reader (not in index.test.ts)

/// Masks one value in warnings, holds every message row back until a `final` commit, and logs its calls.
#[derive(Default)]
struct HoldingSecrets {
    held: RefCell<Vec<AppendableDomainEvent>>,
    log: RefCell<Vec<String>>,
}
impl IngestionSecrets for HoldingSecrets {
    fn redact_event(&self, event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent> {
        let mut event = (*event).clone();
        if let RuntimeEventBody::RuntimeWarning(payload) = &mut event.body {
            payload.message = payload.message.replace("hunter2", "***");
        }
        Rc::new(event)
    }
    fn mask_outgoing(&self, thread_id: &str, events: Vec<AppendableDomainEvent>, mint_id: &dyn Fn() -> String, final_: bool) -> Vec<AppendableDomainEvent> {
        self.log.borrow_mut().push(format!("{thread_id}:{}:{final_}", events.len()));
        let (mut out, held): (Vec<_>, Vec<_>) = events.into_iter().partition(|event| event.as_message_sent().is_none());
        self.held.borrow_mut().extend(held);
        if final_ {
            out.extend(self.held.take().into_iter().map(|mut event| {
                event.event_id = mint_id();
                event
            }));
        }
        out
    }
    fn forget(&self, thread_id: &str) {
        self.log.borrow_mut().push(format!("forget {thread_id}"));
    }
}

/// The redactor sees every event first and every batch last: only a final commit, which runs with an empty outbox too, releases a held tail.
#[rt::test(paused)]
async fn secrets_are_masked_first_and_a_held_tail_is_released_only_by_a_final_commit() {
    let secrets = Rc::new(HoldingSecrets::default());
    let h = harness_with(|options| options.secrets = Some(secrets.clone()));
    h.ingest("runtime.warning", json!({ "message": "the password is hunter2" }), none()).await;
    assert_eq!(h.sink.activities()[0].payload.activity.payload["message"], "the password is ***");
    h.sink.reset();

    h.delta("assistant_text", "one\n\n", item("turn-1", "item-1")).await;
    h.drain().await;
    assert_eq!(h.sink.events(), [], "held, and an empty outbox is no reason to ask again");
    assert_eq!(*secrets.log.borrow(), ["t1:1:false", "t1:1:false"]);
    h.ingestion.drain(IngestionDrainOptions { final_: true }).await.unwrap();
    assert_eq!(h.texts(), [row("assistant:item-1", "one\n\n", true)]);
    assert_eq!(secrets.log.borrow().last().map(String::as_str), Some("t1:0:true"));

    h.flush_thread().await;
    assert_eq!(h.texts().last(), Some(&row("assistant:item-1", "", false)));
    h.ingestion.forget("never-seen").await.unwrap();
    assert_eq!(secrets.log.borrow().last().map(String::as_str), Some("forget never-seen"));
}

/// One sink call at a time per thread, an `ingest` nobody awaits ships all the same, and `forget` waits for the append already in flight.
#[rt::test(paused)]
async fn sink_calls_are_serial_per_thread_and_forget_waits_for_the_one_in_flight() {
    let gates: Rc<RefCell<Vec<rt::Deferred<()>>>> = Rc::default();
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (opened, called) = (gates.clone(), calls.clone());
    let h = harness_with(|options| {
        options.sink = Rc::new(move |thread_id, _| {
            let gate = rt::Deferred::new();
            called.borrow_mut().push(thread_id.to_owned());
            opened.borrow_mut().push(gate.clone());
            Box::pin(async move {
                gate.promise().await;
                Ok(())
            })
        });
    });
    let on = |thread_id: &str| RuntimeEventOverrides { thread_id: Some(thread_id.into()), ..none() };
    let warn = |thread_id: &str| h.ingestion.ingest(runtime_event_json("runtime.warning", json!({ "message": "hi" }), on(thread_id)));
    warn("t1").detach();
    warn("t1").detach();
    warn("t2").detach();
    assert_eq!(*calls.borrow(), Vec::<String>::new(), "never on the caller's stack");
    settle().await;
    assert_eq!(*calls.borrow(), ["t1", "t2"], "t1's second batch waits for its first; t2 waits for nobody");

    let forgotten = h.ingestion.forget("t1");
    gates.borrow()[0].resolve(());
    settle().await;
    assert_eq!(calls.borrow().len(), 3, "a batch already queued is still appended");
    assert!(!forgotten.is_settled());
    gates.borrow()[2].resolve(());
    forgotten.await.unwrap();
}

/// A hook that fails is logged and costs only itself: the thread starts idle, the row is still written, the placeholder is skipped.
#[rt::test(paused)]
async fn a_failing_context_or_checkpoint_hook_is_logged_and_costs_only_itself() {
    let warnings = warnings();
    let h = harness_with(|options| {
        options.thread_context = Some(Rc::new(|_| Err(rt::Error::new("no head"))));
        options.placeholder_checkpoint = Some(Rc::new(|_| Err(rt::Error::new("no repo"))));
        options.logger = Some(warnings.clone());
    });
    h.ingest("turn.diff.updated", json!({ "unifiedDiff": "d" }), turn("turn-1")).await;
    h.ingest("runtime.warning", json!({ "message": "hi" }), none()).await;
    h.drain().await;
    assert_eq!(h.sink.activity_kinds(), ["runtime.warning"]);
    assert_eq!(h.sink.events().len(), 1);
    assert_eq!(*warnings.0.borrow(), ["agent-chat/ingestion: threadContext failed", "agent-chat/ingestion: placeholderCheckpoint failed"]);
}
