//! Port of apps/daemon/src/agent-host/ingestion/fold-integration.test.ts
//!
//! Cross-protocol regressions from ingestion through the real fold and transcript. It lives here, not beside ingestion, because it needs the
//! Claude normaliser and the MCP's transcript.
use claude_sdk::SDKMessage;
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{counting_ids, fixed_clock};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, IngestionDrainOptions};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{
    FakeClock, RecordingLiveness, RecordingSink, RuntimeEventOverrides, counter_id_gen, runtime_event_json,
};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_store_1::agent_host::orchestration::leftover_work::{LeftoverWorkInput, leftover_work_closings};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, RuntimeEvent, RuntimeItemStatus, RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentStatus, ThreadActivityItem,
    ThreadFoldState, ThreadItem, ThreadMessageItem, ThreadMessageKind, ThreadSessionStatus, Turn, TurnState, TurnTokenUsageStatus,
    apply_domain_event, create_empty_thread_state, slim_activity_payload, to_thread_snapshot,
};
use orq_mcp_3::mcp::transcript::{TranscriptEntry, TranscriptEntryKind, TranscriptInclude, TranscriptOptions, transcript_entries};
use rt::json::{self, Value};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const THREAD_ID: &str = "t1";

/// `runtimeEvent(type, payload, overrides)`.
fn event(r#type: &str, payload: Value, overrides: RuntimeEventOverrides) -> Rc<RuntimeEvent> {
    runtime_event_json(r#type, payload, overrides)
}

/// `{ turnId: "turn-1" }`.
fn in_turn() -> RuntimeEventOverrides {
    RuntimeEventOverrides { turn_id: Some("turn-1".to_owned()), ..Default::default() }
}

/// `{ turnId: "turn-1", itemId }`.
fn in_item(item_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { item_id: Some(item_id.to_owned()), ..in_turn() }
}

/// The events ingestion appends for these, once drained.
async fn ingested(events: impl IntoIterator<Item = Rc<RuntimeEvent>>) -> Vec<AppendableDomainEvent> {
    let sink = RecordingSink::new();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    for event in events {
        ingestion.ingest(event).await.expect("ingest");
    }
    ingestion.drain(IngestionDrainOptions::default()).await.expect("drain");
    sink.events()
}

/// Stamp sequences the way the store does and fold. `thread.created` is the host's, not ingestion's, so it is prepended here: ingestion only
/// ever runs on a thread that already exists.
fn fold(events: Vec<AppendableDomainEvent>) -> ThreadFoldState {
    let created: DomainEvent = serde_json::from_value(json!({
        "seq": 1, "eventId": "created", "threadId": THREAD_ID, "occurredAt": "2026-09-21T09:59:00.000Z", "commandId": null,
        "causationEventId": null, "metadata": {}, "type": "thread.created",
        "payload": {
            "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc1",
            "home": "system", "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required",
        },
    }))
    .expect("thread.created");
    let mut state = apply_domain_event(create_empty_thread_state(), &created);
    let mut seq = 1;
    for mut event in events {
        seq += 1;
        event.seq = seq;
        state = apply_domain_event(state, &event);
    }
    state
}

async fn folded(events: impl IntoIterator<Item = Rc<RuntimeEvent>>) -> ThreadFoldState {
    fold(ingested(events).await)
}

/// The event that follows `state` in its log.
fn next_event(state: &ThreadFoldState, event_id: &str, occurred_at: &str, r#type: &str, payload: Value) -> DomainEvent {
    serde_json::from_value(json!({
        "seq": state.seq + 1, "eventId": event_id, "threadId": THREAD_ID, "occurredAt": occurred_at, "commandId": null,
        "causationEventId": null, "metadata": {}, "type": r#type, "payload": payload,
    }))
    .expect("a domain event")
}

fn messages(state: &ThreadFoldState) -> Vec<Rc<ThreadMessageItem>> {
    let messages = state.items.iter().filter_map(|item| match item {
        ThreadItem::Message(message) => Some(message.clone()),
        ThreadItem::Activity(_) => None,
    });
    messages.collect()
}

fn activities(state: &ThreadFoldState) -> Vec<Rc<ThreadActivityItem>> {
    let activities = state.items.iter().filter_map(|item| match item {
        ThreadItem::Activity(activity) => Some(activity.clone()),
        ThreadItem::Message(_) => None,
    });
    activities.collect()
}

/// The turn `turn-1`.
fn turn_one(state: &ThreadFoldState) -> &Turn {
    let turn = state.turns.iter().find(|turn| turn.turn_id.as_deref() == Some("turn-1"));
    turn.expect("the turn must exist after folding")
}

fn agent<'a>(state: &'a ThreadFoldState, id: &str) -> &'a Rc<RuntimeSubagent> {
    let ids = || state.roster.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    state.roster.iter().find(|row| row.id == id).unwrap_or_else(|| panic!("roster had {:?}", ids()))
}

// ingestion output folded by the real fold (§5.1)

/// "the turn settles from session status, and the head tracks the session"
#[rt::test(paused)]
async fn the_turn_settles_and_the_head_tracks_the_session() {
    let state = folded([
        event("thread.started", json!({ "providerThreadId": "prov-9" }), Default::default()),
        event("turn.started", json!({}), in_turn()),
        event("content.delta", json!({ "streamKind": "assistant_text", "delta": "x" }), in_item("item-1")),
        event("turn.completed", json!({ "state": "completed" }), in_turn()),
    ])
    .await;
    let session = &state.head.as_ref().unwrap().session;
    assert_eq!(session.status, ThreadSessionStatus::Ready);
    assert_eq!(session.active_turn_id, None);
    assert_eq!(session.provider_thread_id.as_deref(), Some("prov-9"));
    assert_eq!(turn_one(&state).state, TurnState::Completed);
}

/// "a background shell folds as background, not as a subagent"
#[rt::test(paused)]
async fn a_background_shell_folds_as_background() {
    let started = json!({ "taskId": "task-2", "taskType": "shell", "agentId": "shell-1", "description": "tail -f log" });
    let state = folded([event("task.started", started, Default::default())]).await;
    assert_eq!(agent(&state, "task-2").agent_kind, RuntimeSubagentAgentKind::Background);
}

/// "goal progress rows collapse into one, and the goal follows every replacement"
#[rt::test(paused)]
async fn goal_progress_rows_collapse_into_one() {
    // Keep one row at the place the first tick took, carrying the newest goal state, and the fold derives the thread's goal from the row even
    // when it replaces in place.
    let goal = json!({ "objective": "Make CI green", "status": "active" });
    let mut events = vec![event("thread.goal.updated", json!({ "goal": goal, "change": "set" }), Default::default())];
    for rounds in [1, 2, 3] {
        let mut progress = goal.clone();
        progress["rounds"] = json!(rounds);
        events.push(event("thread.goal.updated", json!({ "goal": progress, "change": "progress" }), Default::default()));
        let call = RuntimeEventOverrides {
            item_id: Some(format!("call-{rounds}")),
            event_id: Some(format!("tool-{rounds}")),
            ..Default::default()
        };
        events.push(event("item.started", json!({ "itemType": "command_execution", "title": format!("step {rounds}") }), call));
    }
    let state = folded(events).await;
    let rows = activities(&state);
    let goal_rows: Vec<_> = rows.iter().filter(|row| row.activity_kind == "goal.updated").collect();
    let progress_id = format!("goal-progress:{THREAD_ID}");
    let progress: Vec<_> = goal_rows.iter().map(|row| row.id.as_str()).filter(|id| id.starts_with("goal-progress:")).collect();
    assert_eq!(progress, [progress_id.as_str()], "one progress row, however many ticks");
    assert_eq!(goal_rows.len(), 2, "the set row and the one progress row");
    let goal = state.goal.as_ref().and_then(Option::as_ref);
    assert_eq!(goal.and_then(|goal| goal.goal.rounds), Some(3.0), "the goal follows the in-place replacement");
    // Ordering: replaced in place, at the first tick's position: before the first tool row, not after the last.
    let position = |id: &str| rows.iter().position(|row| row.id == id).unwrap_or_else(|| panic!("no row {id}"));
    assert!(position(&progress_id) < position("tool-1"), "the row keeps the position its first tick took");
}

/// "a later delta that omits the fields never strips them"
#[rt::test(paused)]
async fn a_later_delta_never_strips_the_fields() {
    // An `agentMessage` phase exactly as Codex's live normaliser reports it: in `detail` AND in `data.phase` (`adapters/codex/items.rs`).
    let phase = json!({ "phase": "commentary", "delivery": null, "questions": null });
    let started = json!({ "itemType": "assistant_message", "detail": "commentary", "data": phase });
    let state = folded([
        event("item.started", started, in_item("item-1")),
        event("content.delta", json!({ "streamKind": "assistant_text", "delta": "one\n\n" }), in_item("item-1")),
    ])
    .await;
    assert_eq!(messages(&state)[0].message_kind, Some(ThreadMessageKind::Commentary));
    // Then a hand-built delta with no fields: the shape an older adapter would produce.
    let payload = json!({ "messageId": "assistant:item-1", "role": "assistant", "text": "two", "streaming": true, "turnId": "turn-1" });
    let legacy = next_event(&state, "legacy", "2026-09-21T10:00:05.000Z", "thread.message-sent", payload);
    let state = apply_domain_event(state, &legacy);
    let messages = messages(&state);
    assert_eq!(messages[0].message_kind, Some(ThreadMessageKind::Commentary));
    assert_eq!(messages[0].text, "one\n\ntwo");
}

/// "E3/R5 #2: a user Stop via ${label} settles the turn INTERRUPTED"
#[rt::test(paused)]
async fn a_user_stop_settles_the_turn_interrupted() {
    // E3 confirmed R5 #2 in the running system: an Escape-interrupted Codex turn rendered "Worked for 9.7s" as completed. All four adapters end
    // an interrupt through one of these two frames, so both are covered end to end.
    for (r#type, payload) in [
        ("turn.completed", json!({ "state": "interrupted" })),
        ("turn.completed", json!({ "state": "cancelled" })),
        ("turn.aborted", json!({ "reason": "user" })),
    ] {
        let label = format!("{type} {payload}");
        let state = folded([
            event("turn.started", json!({}), in_turn()),
            event("content.delta", json!({ "streamKind": "assistant_text", "delta": "half a" }), in_item("item-1")),
            event(r#type, payload, in_turn()),
        ])
        .await;
        assert_eq!(turn_one(&state).state, TurnState::Interrupted, "{label}: a Stop is never a completed turn");
        let session = &state.head.as_ref().unwrap().session;
        assert_eq!(session.status, ThreadSessionStatus::Stopped, "{label}");
        assert_eq!(session.last_error, None, "{label}: a Stop is not an error");
    }
}

/// "E10: turn.completed's tokenUsage and cost reach Turn"
#[rt::test(paused)]
async fn token_usage_and_cost_reach_the_turn() {
    let usage = json!({
        "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 28_784, "outputTokens": 64, "cachedInputTokens": 19_200,
        "hasSubagents": false,
    });
    let state = folded([
        event("turn.started", json!({}), in_turn()),
        event("turn.completed", json!({ "state": "completed", "totalCostUsd": 0.0412, "tokenUsage": usage }), in_turn()),
    ])
    .await;
    let turn = turn_one(&state);
    assert_eq!(turn.state, TurnState::Completed);
    let usage = turn.token_usage.as_ref().unwrap();
    assert_eq!(usage.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!(usage.input_tokens, Some(28_784));
    assert_eq!(usage.output_tokens, Some(64));
    assert_eq!(turn.total_cost_usd, Some(0.0412));
}

/// "E10: an interrupted turn keeps the usage it managed to report"
#[rt::test(paused)]
async fn an_interrupted_turn_keeps_its_usage() {
    let usage = json!({ "usageScope": "main_agent", "usageStatus": "partial", "inputTokens": 120, "hasSubagents": false });
    let state = folded([
        event("turn.started", json!({}), in_turn()),
        event("turn.aborted", json!({ "reason": "user", "tokenUsage": usage }), in_turn()),
    ])
    .await;
    let turn = turn_one(&state);
    assert_eq!(turn.state, TurnState::Interrupted);
    let usage = turn.token_usage.as_ref().unwrap();
    assert_eq!(usage.usage_status, TurnTokenUsageStatus::Partial);
    assert_eq!(usage.input_tokens, Some(120));
}

/// "E10: a replayed terminal event never rewrites a settled turn's numbers"
#[rt::test(paused)]
async fn a_replayed_terminal_event_rewrites_nothing() {
    let completed = |cost: i64, input: i64, output: i64| {
        let usage = json!({
            "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": input, "outputTokens": output, "hasSubagents": false,
        });
        event("turn.completed", json!({ "state": "completed", "totalCostUsd": cost, "tokenUsage": usage }), in_turn())
    };
    let state = folded([event("turn.started", json!({}), in_turn()), completed(1, 10, 1), completed(999, 999, 999)]).await;
    let turn = turn_one(&state);
    assert_eq!(turn.total_cost_usd, Some(1.0));
    assert_eq!(turn.token_usage.as_ref().unwrap().input_tokens, Some(10));
}

// A re-engaged subagent folds as a new run (the relaunch contract).
//
// The relaunch contract every agent-surfacing adapter keeps (AGENTS.md, "Agent rows must survive resumes and retention", rule 1), in the shapes
// OpenCode and Codex write: an agent's first start carries a launch id, a re-engagement starts it again under a NEW one before any row of the
// new run, and the run ends with the adapter's usual end row. The fold did not change for it; these pin that its rules read those rows as a new
// run, and why only a start will do.

const CHILD: &str = "child-1";

/// A task row stamped with the agent's own id, as OpenCode and Codex write every one.
fn task(r#type: &str, payload: Value) -> Rc<RuntimeEvent> {
    let mut linked = json!({ "taskId": CHILD, "taskType": "subagent", "agentId": CHILD, "title": "explorer" });
    json::spread(linked.as_object_mut().unwrap(), &payload);
    event(r#type, linked, RuntimeEventOverrides { agent_id: Some(CHILD.to_owned()), ..in_turn() })
}

/// One tool call the agent makes: two rows of its own window.
fn tool_call(index: usize) -> [Rc<RuntimeEvent>; 2] {
    let row = |r#type: &str, status: &str| {
        let payload = json!({ "itemType": "command_execution", "title": format!("ls {index}"), "agentId": CHILD, "status": status });
        event(r#type, payload, RuntimeEventOverrides { agent_id: Some(CHILD.to_owned()), ..in_item(&format!("call-{index}")) })
    };
    [row("item.started", "inProgress"), row("item.completed", "completed")]
}

/// How an adapter writes an agent's run.
struct Shape {
    adapter: &'static str,
    /// The first run's launch id, then the relaunch's.
    launches: [&'static str; 2],
    /// A run's rows from its start, by `toolUseId`.
    run: fn(&str) -> Vec<Rc<RuntimeEvent>>,
    /// A run's end, as the adapter writes it, by `toolUseId` and result.
    end: fn(&str, &str) -> Vec<Rc<RuntimeEvent>>,
}

const OPENCODE: Shape = Shape {
    adapter: "OpenCode",
    launches: ["call_first", "call_resume"],
    // The parent's running `task` part starts it; the child's busy status.
    run: |tool_use_id| {
        vec![
            task("task.started", json!({ "toolUseId": tool_use_id, "description": "list files" })),
            task("task.progress", json!({ "toolUseId": tool_use_id, "description": "list files", "status": "running" })),
            task("task.updated", json!({ "toolUseId": tool_use_id, "status": "running" })),
        ]
    },
    // The child's idle status, then its end, carrying the `task` part's output when the part settled first.
    end: |tool_use_id, result| {
        vec![
            task("task.updated", json!({ "toolUseId": tool_use_id, "status": "idle" })),
            task("task.completed", json!({ "toolUseId": tool_use_id, "status": "completed", "summary": result })),
        ]
    },
};

const CODEX: Shape = Shape {
    adapter: "Codex",
    launches: ["codex-launch:sub-1", "codex-run:child-turn-2"],
    // The launch record, or the child's own turn, starts it; the turn is a progress row: ONE row, replaced in place at its first position.
    run: |tool_use_id| {
        vec![
            task("task.started", json!({ "toolUseId": tool_use_id, "description": "explorer", "agentPath": "/root/explorer" })),
            task("task.progress", json!({ "description": format!("agent {CHILD}"), "status": "running" })),
        ]
    },
    // The child's `turn/completed` (a resumable child rests `idle`), then the parent's `subAgentActivity completed`, which carries no result.
    end: |_, _| vec![task("task.updated", json!({ "status": "idle" })), task("task.completed", json!({ "status": "completed" }))],
};

/// "${shape.adapter}: a relaunched run survives 300 agent-owned tool calls"
#[rt::test(paused)]
async fn a_relaunched_run_survives_300_tool_calls() {
    for Shape { adapter, launches: [first, relaunch], run, end } in [OPENCODE, CODEX] {
        let mut events = vec![event("turn.started", json!({}), in_turn())];
        events.extend(run(first));
        events.extend(end(first, "first result"));
        events.extend(run(relaunch));
        events.extend((0..300).flat_map(tool_call));
        let state = folded(events).await;
        assert!(state.evicted.is_some_and(|evicted| evicted.activities), "{adapter}: the agent's window was trimmed");
        let status_row = state.activities.iter().any(|row| row.activity_kind == "task.updated");
        assert!(!status_row, "{adapter}: every status row of both runs is gone");
        // The launches and the first run's end are anchors retention never drops.
        let child = agent(&state, CHILD);
        assert_eq!(child.status, RuntimeSubagentStatus::Running, "{adapter}");
        assert_eq!(child.activation_count, 2, "{adapter}");
    }
}

// A Claude subagent's calls, from the normaliser through the real fold

/// Every tool row of one call, by `payload.toolUseId`.
fn call_rows(state: &ThreadFoldState, call_id: &str) -> Vec<Rc<ThreadActivityItem>> {
    let mut rows = activities(state);
    rows.retain(|row| row.activity_kind.starts_with("tool.") && row.payload.get("toolUseId").and_then(Value::as_str) == Some(call_id));
    rows
}

/// `[activityKind, turnId]` of each.
fn rows_of(state: &ThreadFoldState, call_id: &str) -> Vec<(String, Option<String>)> {
    call_rows(state, call_id).iter().map(|row| (row.activity_kind.clone(), row.turn_id.clone())).collect()
}

/// These kinds, all on one turn.
fn on_turn(kinds: &[&str], turn_id: &str) -> Vec<(String, Option<String>)> {
    kinds.iter().map(|&kind| (kind.to_owned(), Some(turn_id.to_owned()))).collect()
}

/// A real Claude normaliser and every event it has emitted.
struct Claude {
    normalizer: ClaudeNormalizer,
    events: RefCell<Vec<Rc<RuntimeEvent>>>,
}
impl Claude {
    /// With `turn-1` begun.
    fn new() -> Self {
        let normalizer = ClaudeNormalizer::new(NormalizerOptions::new(THREAD_ID, fixed_clock(None), counting_ids()));
        let claude = Self { normalizer, events: RefCell::default() };
        claude.begin_turn("turn-1");
        claude
    }
    fn begin_turn(&self, turn_id: &str) {
        self.push(self.normalizer.begin_turn(ClaudeTurnStart { turn_id: turn_id.to_owned(), ..Default::default() }));
    }
    fn push(&self, events: Vec<RuntimeEvent>) {
        self.events.borrow_mut().extend(events.into_iter().map(Rc::new));
    }
    /// One frame over `{ uuid: "u", session_id: "s" }`.
    fn feed(&self, frame: Value) {
        let mut message = json!({ "uuid": "u", "session_id": "s" });
        json::spread(message.as_object_mut().unwrap(), &frame);
        self.push(self.normalizer.handle_message(&SDKMessage::new(message)));
    }
    /// One of the parent's own stream events.
    fn stream(&self, event: Value) {
        self.feed(json!({ "type": "stream_event", "parent_tool_use_id": null, "event": event }));
    }
    fn events(&self) -> Vec<Rc<RuntimeEvent>> {
        self.events.borrow().clone()
    }
}

/// The `result` that ends a parent's turn, with `extra` over it.
fn result(extra: Value) -> Value {
    let mut result = json!({
        "type": "result", "result": "", "num_turns": 1, "usage": {}, "modelUsage": {}, "total_cost_usd": 0, "duration_ms": 1,
        "duration_api_ms": 1, "permission_denials": [],
    });
    json::spread(result.as_object_mut().unwrap(), &extra);
    result
}

fn success() -> Value {
    result(json!({ "subtype": "success", "is_error": false, "stop_reason": "end_turn" }))
}

/// The tool entries `read_transcript` serves of these items.
fn tool_entries(state: &ThreadFoldState, slim: bool) -> Vec<TranscriptEntry> {
    let mut snapshot = to_thread_snapshot(state).expect("snapshot");
    if slim {
        // The snapshot slimmed as every read is.
        for item in &mut snapshot.items {
            if let ThreadItem::Activity(activity) = item {
                let payload = slim_activity_payload(&activity.payload).into_owned();
                *activity = Rc::new(ThreadActivityItem { payload, ..(**activity).clone() });
            }
        }
    }
    let options = TranscriptOptions { turns: 5, include: &[TranscriptInclude::Tools], max_chars: 100_000, ..Default::default() };
    let mut entries = transcript_entries(&snapshot, options).entries;
    entries.retain(|entry| entry.kind == TranscriptEntryKind::Tool);
    entries
}

/// `[status, command]` of each call as read_transcript serves it.
fn entries_of(state: &ThreadFoldState) -> Vec<(String, Option<String>)> {
    let tools = tool_entries(state, true).into_iter().map(|entry| entry.tool.expect("a tool entry has its tool"));
    tools.map(|tool| (tool.status, tool.command)).collect()
}

/// `state` rewound to its first turn.
fn reverted_to_turn_one(state: &ThreadFoldState) -> ThreadFoldState {
    let revert = next_event(state, "revert", "2026-09-21T10:05:00.000Z", "thread.reverted", json!({ "turnCount": 1 }));
    apply_domain_event(state.clone(), &revert)
}

/// The keys of what the next host start would close.
fn closing_keys(state: &ThreadFoldState) -> Vec<String> {
    let closing_ids = Cell::new(0);
    let next_id = || {
        closing_ids.set(closing_ids.get() + 1);
        format!("closing-{}", closing_ids.get())
    };
    let closings = leftover_work_closings(state, LeftoverWorkInput::new("2026-09-21T11:00:00.000Z", &next_id));
    closings.into_iter().map(|closing| closing.key).collect()
}

/// "a background agent's call keeps one turn and one owner past the parent's result, and its words settle"
#[rt::test(paused)]
async fn a_background_agents_call_keeps_one_turn_and_one_owner() {
    let claude = Claude::new();
    let nested = |content: Value| {
        let message = json!({ "role": "assistant", "model": "claude-sonnet-5", "content": content });
        claude.feed(json!({ "type": "assistant", "parent_tool_use_id": "toolu_A", "message": message }));
    };
    let nested_result = |tool_use_id: &str, content: &str| {
        let content = json!([{ "type": "tool_result", "tool_use_id": tool_use_id, "content": content }]);
        claude.feed(json!({ "type": "user", "parent_tool_use_id": "toolu_A", "message": { "role": "user", "content": content } }));
    };
    // The parent launches a BACKGROUND agent (CLI 2.1.280's default): its Agent call answers at once, and the agent works on after the result.
    let launch = json!({ "type": "tool_use", "id": "toolu_A", "name": "Agent", "input": { "description": "bg", "prompt": "p" } });
    claude.stream(json!({ "type": "content_block_start", "index": 0, "content_block": launch }));
    claude.feed(json!({
        "type": "system", "subtype": "task_started", "task_id": "task-A", "tool_use_id": "toolu_A", "description": "bg",
        "task_type": "local_agent", "is_backgrounded": true,
    }));
    let launched = json!([{ "type": "tool_result", "tool_use_id": "toolu_A", "content": "Async agent launched." }]);
    claude.feed(json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": launched } }));
    nested(json!([{ "type": "tool_use", "id": "toolu_X", "name": "Bash", "input": { "command": "sleep 5; echo x" } }]));
    claude.feed(success());
    // Everything below lands between parent turns.
    nested_result("toolu_X", "x\n");
    nested(json!([{ "type": "tool_use", "id": "toolu_Y", "name": "Bash", "input": { "command": "ls" } }]));
    nested_result("toolu_Y", "a.txt\nb.txt\n");
    nested(json!([{ "type": "thinking", "thinking": "Both files are there." }]));
    nested(json!([{ "type": "text", "text": "Found a.txt and b.txt." }]));
    claude.feed(json!({
        "type": "system", "subtype": "task_notification", "task_id": "task-A", "tool_use_id": "toolu_A", "status": "completed",
        "output_file": "", "summary": "Found both.",
    }));

    let state = folded(claude.events()).await;

    for (call_id, turn_id) in [("toolu_X", Some("turn-1")), ("toolu_Y", None)] {
        let rows = call_rows(&state, call_id);
        let kinds: Vec<_> = rows.iter().map(|row| row.activity_kind.as_str()).collect();
        // Started, its result, its output, its end: once each.
        assert_eq!(kinds, ["tool.started", "tool.updated", "tool.output", "tool.completed"], "{call_id}");
        for row in &rows {
            let owner = (row.turn_id.as_deref(), row.agent_id.as_deref());
            assert_eq!(owner, (turn_id, Some("task-A")), "{call_id}: one call, one turn key, one owner");
        }
        let completed = rows.last().unwrap();
        assert_eq!(completed.status, Some(RuntimeItemStatus::Completed), "{call_id} finished for real");
        let result = completed.payload.get("data").and_then(|data| data.get("result"));
        assert!(result.is_some(), "{call_id}'s completion carries its real result");
    }

    let mut agent_messages = messages(&state);
    agent_messages.retain(|message| message.agent_id.as_deref() == Some("task-A"));
    let rows: Vec<_> =
        agent_messages.iter().map(|message| json!([message.role, message.text, message.turn_id, message.streaming])).collect();
    // A background agent's words settle between parent turns.
    assert_eq!(
        rows,
        [json!(["reasoning", "Both files are there.", null, false]), json!(["assistant", "Found a.txt and b.txt.", null, false])]
    );
}

/// "a woken parent's call rides its synthetic turn — its held stream replayed into it — and a rewind to before that turn removes it"
#[rt::test(paused)]
async fn a_woken_parents_call_rides_its_synthetic_turn() {
    let claude = Claude::new();
    claude.feed(success());
    // Woken between prompts, the parent streams a tool_use (its start and an early input update) BEFORE the complete frame that opens its
    // synthetic turn. The normaliser holds that message (`preTurnStream`) and replays it into the turn the frame opens, so every row of the call
    // rides that turn.
    claude.stream(json!({ "type": "message_start", "message": { "id": "msg_wake", "role": "assistant", "content": [], "usage": {} } }));
    let block = json!({ "type": "tool_use", "id": "toolu_P", "name": "Bash", "input": {} });
    claude.stream(json!({ "type": "content_block_start", "index": 0, "content_block": block }));
    let input = json!({ "type": "input_json_delta", "partial_json": r#"{"command":"cat out.txt"}"# });
    claude.stream(json!({ "type": "content_block_delta", "index": 0, "delta": input }));
    let call = json!([{ "type": "tool_use", "id": "toolu_P", "name": "Bash", "input": { "command": "cat out.txt" } }]);
    claude.feed(json!({
        "type": "assistant", "uuid": "u-wake", "parent_tool_use_id": null,
        "message": { "id": "msg_wake", "role": "assistant", "model": "claude-opus-5", "content": call },
    }));
    let opened = claude.events();
    let done = json!([{ "type": "tool_result", "tool_use_id": "toolu_P", "content": "done\n" }]);
    claude.feed(json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": done } }));
    claude.feed(success());

    // While it runs, its result still to come, the call's start and input update are on the turn, so it is the running call it is, for the MCP
    // as for the GUI's live run; nothing of it is turnless, so no adoption row.
    let live = folded(opened).await;
    let synthetic = live.turns.iter().find(|turn| turn.turn_id.as_deref() != Some("turn-1")).and_then(|turn| turn.turn_id.clone());
    let synthetic = synthetic.filter(|id| !id.is_empty()).expect("the woken parent's answer is a turn of its own");
    assert_eq!(rows_of(&live, "toolu_P"), on_turn(&["tool.started", "tool.updated"], &synthetic));
    let entry = |status: &str| (status.to_owned(), Some("cat out.txt".to_owned()));
    assert_eq!(entries_of(&live), [entry("inProgress")]);

    let state = folded(claude.events()).await;
    let kinds = ["tool.started", "tool.updated", "tool.output", "tool.completed"];
    assert_eq!(rows_of(&state, "toolu_P"), on_turn(&kinds, &synthetic));
    assert_eq!(entries_of(&state), [entry("completed")]);

    // Rewind to turn 1: the synthetic turn goes, and the whole call with it; nothing of it was written before the turn existed. (A log written
    // before the hold keeps a woken call's turnless start and early update past such a rewind; the read side leaves those alone, `anchorsCall`.)
    let reverted = reverted_to_turn_one(&state);
    assert_eq!(rows_of(&reverted, "toolu_P"), []);
    assert_eq!(entries_of(&reverted), []);

    // The next host start (a deploy's drain-restart is enough) closes what a dead process left open, and finds nothing of this call to close: no
    // closer brings it back as a failed row.
    assert_eq!(closing_keys(&reverted), [] as [&str; 0]);
}

/// "a call an interrupted message's tail streams after its turn ended is that turn's, closed on it — the next turn holds none of it"
#[rt::test(paused)]
async fn a_call_streamed_after_an_interrupt_is_the_ended_turns() {
    let claude = Claude::new();
    claude.stream(json!({ "type": "message_start", "message": { "id": "msg_cut", "role": "assistant", "content": [], "usage": {} } }));
    // Capture 10's interrupt: the `result` that ends the run, and no stream frame of the cut message after it.
    claude.feed(result(json!({
        "subtype": "error_during_execution", "is_error": true, "stop_reason": "tool_use", "terminal_reason": "aborted_streaming",
        "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"],
    })));
    // Were a tail to stream anyway, its call could never run: the run it belonged to is over.
    let block = json!({ "type": "tool_use", "id": "toolu_W", "name": "Bash", "input": {} });
    claude.stream(json!({ "type": "content_block_start", "index": 0, "content_block": block }));
    let input = json!({ "type": "input_json_delta", "partial_json": r#"{"command":"npm test"}"# });
    claude.stream(json!({ "type": "content_block_delta", "index": 0, "delta": input }));
    // The user's next prompt: a turn of its own, which the call has nothing to do with.
    claude.begin_turn("turn-2");
    claude.feed(success());

    let state = folded(claude.events()).await;
    let turns: Vec<_> = state.turns.iter().map(|turn| turn.turn_id.as_deref()).collect();
    assert_eq!(turns, [Some("turn-1"), Some("turn-2")]);
    let closed_on_its_turn = on_turn(&["tool.started", "tool.completed"], "turn-1");
    assert_eq!(rows_of(&state, "toolu_W"), closed_on_its_turn);
    let statuses: Vec<_> = tool_entries(&state, false).into_iter().map(|entry| (entry.turn, entry.tool.unwrap().status)).collect();
    assert_eq!(statuses, [(Some(1), "failed".to_owned())], "a call of the interrupted turn, never running");

    // A rewind to before the user's prompt keeps it with its turn; nothing of it is turnless, and the next host start finds nothing of it to
    // close.
    let reverted = reverted_to_turn_one(&state);
    assert_eq!(rows_of(&reverted, "toolu_W"), closed_on_its_turn);
    assert_eq!(closing_keys(&reverted), [] as [&str; 0]);
}
