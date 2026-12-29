//! Port of apps/daemon/src/agent-host/adapters/claude/normalize.test.ts, the describes on the turn, the stream, the demux, compaction, the
//! context meter and failures; the ones on tasks, shells and subagents are in `normalize_tasks_test.rs`.
//!
//! Captured Claude protocol behavior and normalization regressions. Assertions protect the content, identity and terminal state
//! delivered to callers; fixture provenance is recorded in test/fixtures/claude/README.md.
use super::super::fixtures::{FixtureLine, counting_ids, event_types, fixed_clock, read_claude_fixture, replay_claude_fixture};
use super::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use claude_sdk::SDKMessage;
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ProviderUsageWindowKind, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody, RuntimeFailureReason,
    RuntimeItemStatus, RuntimePlanStepStatus, RuntimeSessionState, RuntimeTaskCompletedStatus, RuntimeThreadState, RuntimeTurnState,
    ThreadStateChangedPayload, ThreadTokenUsage, TurnCompletedPayload, TurnTokenUsageStatus,
};
use rt::json::{self, Value, with};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

fn new_normalizer() -> ClaudeNormalizer {
    ClaudeNormalizer::new(NormalizerOptions::new("t", fixed_clock(None), counting_ids()))
}
fn begin(normalizer: &ClaudeNormalizer, turn_id: &str) -> Vec<RuntimeEvent> {
    normalizer.begin_turn(ClaudeTurnStart { turn_id: turn_id.into(), ..Default::default() })
}
fn feed(normalizer: &ClaudeNormalizer, frame: Value) -> Vec<RuntimeEvent> {
    normalizer.handle_message(&frame.into())
}
fn feed_all(normalizer: &ClaudeNormalizer, frames: &[Value]) -> Vec<RuntimeEvent> {
    frames.iter().flat_map(|frame| feed(normalizer, frame.clone())).collect()
}
fn count(events: &[RuntimeEvent], kind: &str) -> usize {
    events.iter().filter(|event| event.event_type().as_str() == kind).count()
}
fn position(events: &[RuntimeEvent], found: impl Fn(&RuntimeEvent) -> bool) -> Option<usize> {
    events.iter().position(found)
}
fn warnings(events: &[RuntimeEvent]) -> Vec<&str> {
    events.iter().filter_map(|event| Some(event.as_runtime_warning()?.payload.message.as_str())).collect()
}
fn completed_turns(events: &[RuntimeEvent]) -> Vec<&TurnCompletedPayload> {
    events.iter().filter_map(|event| Some(event.as_turn_completed()?.payload)).collect()
}
fn thread_states(events: &[RuntimeEvent]) -> Vec<&ThreadStateChangedPayload> {
    events.iter().filter_map(|event| Some(event.as_thread_state_changed()?.payload)).collect()
}
fn usages(events: &[RuntimeEvent]) -> Vec<&ThreadTokenUsage> {
    events.iter().filter_map(|event| Some(&event.as_thread_token_usage_updated()?.payload.usage)).collect()
}
/// The text of the deltas of one kind, with the turn each rides.
fn deltas(events: &[RuntimeEvent], kind: RuntimeContentStreamKind) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    for event in events {
        if let RuntimeEventBody::ContentDelta(payload) = &event.body
            && payload.stream_kind == kind
        {
            found.push((payload.delta.as_str(), event.turn_id.as_deref()));
        }
    }
    found
}
/// The chunks a call's `tool_result` becomes: command and file-change output.
fn output_deltas<'e>(events: &'e [RuntimeEvent], item_id: &str) -> Vec<&'e RuntimeEvent> {
    let output = [RuntimeContentStreamKind::CommandOutput, RuntimeContentStreamKind::FileChangeOutput];
    let is_output = |event: &RuntimeEvent| event.as_content_delta().is_some_and(|event| output.contains(&event.payload.stream_kind));
    events.iter().filter(|event| is_output(event) && event.item_id.as_deref() == Some(item_id)).collect()
}
fn is_started_message(event: &RuntimeEvent) -> bool {
    event.as_item_started().is_some_and(|event| event.payload.item_type == CanonicalItemType::AssistantMessage)
}
fn is_completed_message(event: &RuntimeEvent) -> bool {
    event.as_item_completed().is_some_and(|event| event.payload.item_type == CanonicalItemType::AssistantMessage)
}
fn item_ids(events: &[RuntimeEvent], found: impl Fn(&RuntimeEvent) -> bool) -> Vec<String> {
    events.iter().filter(|event| found(event)).map(|event| event.item_id.clone().unwrap_or_default()).collect()
}
/// Each assistant item's streamed text, in the order they first said something.
fn assistant_text(events: &[RuntimeEvent]) -> IndexMap<String, String> {
    let mut by_item: IndexMap<String, String> = IndexMap::new();
    for event in events {
        if let Some(delta) = event.as_content_delta()
            && delta.payload.stream_kind == RuntimeContentStreamKind::AssistantText
        {
            by_item.entry(event.item_id.clone().unwrap_or_default()).or_default().push_str(&delta.payload.delta);
        }
    }
    by_item
}
fn assistant_texts(events: &[RuntimeEvent]) -> Vec<String> {
    assistant_text(events).into_values().collect()
}

fn stream(event: Value) -> Value {
    json!({ "type": "stream_event", "event": event, "uuid": "u", "session_id": "s", "parent_tool_use_id": null })
}
fn message_start(id: &str) -> Value {
    stream(json!({ "type": "message_start", "message": { "id": id, "role": "assistant", "content": [], "usage": {} } }))
}
fn block_start(index: usize, content_block: Value) -> Value {
    stream(json!({ "type": "content_block_start", "index": index, "content_block": content_block }))
}
fn block_delta(index: usize, delta: Value) -> Value {
    stream(json!({ "type": "content_block_delta", "index": index, "delta": delta }))
}
fn block_stop(index: usize) -> Value {
    stream(json!({ "type": "content_block_stop", "index": index }))
}
fn assistant(message_id: &str, uuid: &str, block: Value) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "session_id": "s",
        "parent_tool_use_id": null,
        "message": { "id": message_id, "role": "assistant", "model": "claude-opus-5", "content": [block], "stop_reason": null }
    })
}

mod fixture_replay {
    use super::*;

    /// 01: a plain text turn streams and settles
    #[test]
    fn f01_a_plain_text_turn_streams_and_settles() {
        let events = replay_claude_fixture("01-init-plain-text.ndjson").events;
        let types = event_types(&events);
        for kind in ["thread.started", "turn.started", "content.delta", "thread.token-usage.updated"] {
            assert!(types.contains(&kind), "{kind}");
        }

        let text: String = deltas(&events, RuntimeContentStreamKind::AssistantText).iter().map(|(text, _)| *text).collect();
        assert_eq!(text, "OK");

        let completed = completed_turns(&events)[0];
        assert_eq!(completed.state, RuntimeTurnState::Completed);
        assert_eq!(completed.stop_reason, Some(Some("end_turn".to_owned())));
        let usage = completed.token_usage.as_ref().unwrap();
        assert_eq!(usage.usage_status, TurnTokenUsageStatus::Complete);
        assert!(!usage.has_subagents);
        assert!(completed.total_cost_usd.is_some());
    }

    /// 02: an auto-allowed tool produces item rows and no approval
    #[test]
    fn f02_an_auto_allowed_tool_produces_item_rows_and_no_approval() {
        let events = replay_claude_fixture("02-tool-read-auto-allowed.ndjson").events;
        let types = event_types(&events);
        // The CLI gates first and silently: there is no request at all here.
        assert!(!types.contains(&"request.opened"));
        assert!(types.contains(&"item.started"));
        assert!(types.contains(&"item.completed"));
        let started = events.iter().filter_map(|event| event.as_item_started());
        assert!(started.into_iter().any(|event| event.payload.item_type == CanonicalItemType::CommandExecution));
    }

    /// 07: a subagent and a background shell carry full linkage on every row
    #[test]
    fn f07_a_subagent_and_a_background_shell_carry_full_linkage() {
        let events = replay_claude_fixture("07-subagent-task.ndjson").events;
        let started: Vec<_> = events.iter().filter_map(|event| event.as_task_started()).collect();
        assert!(started.len() >= 2);
        let by_type = |kind: &str| started.iter().find(|event| event.payload.task_type.as_deref() == Some(kind));
        let agent = by_type("local_agent").expect("expected a local_agent task").payload;
        assert_eq!(agent.role.as_deref(), Some("Explore"));
        assert!(agent.tool_use_id.as_deref().is_some_and(|id| !id.is_empty()));
        assert!(agent.title.as_deref().is_some_and(|title| !title.is_empty()));
        let is_agent_start = |line: &FixtureLine| {
            json::get_str(&line.data, &["subtype"]) == Some("task_started")
                && json::get_str(&line.data, &["task_type"]) == Some("local_agent")
        };
        let captured = read_claude_fixture("07-subagent-task.ndjson").into_iter().find(is_agent_start).unwrap();
        let prompt = json::get_str(&captured.data, &["prompt"]).unwrap();
        assert!(prompt.starts_with("Read the file b.txt"));
        assert_eq!(agent.prompt.as_deref(), Some(prompt));
        assert_eq!(agent.description.as_deref(), Some("Read b.txt first word"));
        let nested_output = output_deltas(&events, "toolu_01NF7VUp1VvXRismHVn2CXN4");
        assert_eq!(nested_output.len(), 1);
        assert_eq!(nested_output[0].agent_id.as_ref(), Some(&agent.task_id));
        assert!(nested_output[0].as_content_delta().unwrap().payload.delta.starts_with("-rw-r--r--"));
        let launch_output = output_deltas(&events, "toolu_01GhZ3hhWWdJYQ15ru7U9Gob");
        assert_eq!(launch_output.len(), 1);
        assert_eq!(launch_output[0].agent_id, None);

        // task_updated carries only {task_id, patch} on the wire; the adapter must carry identity forward so the row is still self-describing.
        let mut updated = events.iter().filter_map(|event| event.as_task_updated());
        let agent_update = updated.find(|event| event.payload.task_id == agent.task_id).unwrap().payload;
        assert_eq!(agent_update.task_type.as_deref(), Some("local_agent"));
        assert_eq!(agent_update.role.as_deref(), Some("Explore"));
        assert_eq!(agent_update.tool_use_id, agent.tool_use_id);

        let mut completed = events.iter().filter_map(|event| event.as_task_completed());
        assert!(completed.any(|event| event.payload.status == RuntimeTaskCompletedStatus::Completed));
        // The background Bash is a separate task type.
        let shell = by_type("local_bash").unwrap().payload;
        assert_eq!(shell.prompt, None);
        // This capture predates `is_backgrounded`; the field is absent, not false, and an absent field must never read as "foreground" (which
        // would hide the row this capture proves exists).
        assert_eq!(shell.is_backgrounded, None);

        // The shell's own drill-in surface: one `command_execution` item under the task's id, carrying the command the CLI never streams.
        let item_id = format!("bgshell:{}", shell.task_id);
        let mut items = events.iter().filter_map(|event| event.as_item_started());
        let shell_item = items
            .find(|event| event.item_id.as_deref() == Some(&item_id))
            .expect("a background shell with no item shows 'nothing reported yet'");
        assert_eq!(shell_item.agent_id.as_ref(), Some(&shell.task_id));
        assert_eq!(shell_item.payload.detail.as_deref(), Some("sleep 20 && echo slept"));
        assert_eq!(
            shell_item.payload.data,
            Some(json!({
                "toolName": "Bash",
                "input": { "command": "sleep 20 && echo slept", "description": "Sleep 20 seconds then print slept" },
                "background": true
            }))
        );

        // The turn knows it had subagents.
        assert!(completed_turns(&events).iter().any(|turn| turn.token_usage.as_ref().is_some_and(|usage| usage.has_subagents)));
    }

    /// 08: the step list is TaskCreate/TaskUpdate, not TodoWrite
    #[test]
    fn f08_the_step_list_is_task_create_and_task_update() {
        let events = replay_claude_fixture("08-todowrite.ndjson").events;
        let plans: Vec<_> = events.iter().filter_map(|event| Some(&event.as_turn_plan_updated()?.payload.plan)).collect();
        assert!(plans.len() >= 3, "expected plan updates, got {}", plans.len());
        let last = plans[plans.len() - 1];
        assert!(last.len() >= 3);
        assert!(last.iter().any(|step| step.status == RuntimePlanStepStatus::Completed));
        // Those tool calls are to-do bookkeeping, never file changes.
        let is_step_list = |payload: &&orq_api_agent_chat_13::api_pkg::agent_chat::ItemLifecyclePayload| {
            let name = payload.data.as_ref().and_then(|data| json::get_str(data, &["toolName"]));
            name.is_some_and(|name| name.starts_with("Task"))
        };
        let started = events.iter().filter_map(|event| Some(event.as_item_started()?.payload));
        let items: Vec<_> = started.filter(is_step_list).collect();
        assert!(!items.is_empty());
        assert!(items.iter().all(|payload| payload.item_type == CanonicalItemType::DynamicToolCall));
    }

    /// a deleted step leaves the plan, and a list that became empty clears it
    #[test]
    fn a_deleted_step_leaves_the_plan() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let plans_after = |name: &str, input: Value, result: Value| -> Vec<Value> {
            feed(
                &normalizer,
                json!({
                    "type": "stream_event", "uuid": "u", "session_id": "s", "parent_tool_use_id": null,
                    "event": {
                        "type": "content_block_start", "index": 0,
                        "content_block": { "type": "tool_use", "id": "toolu_step", "name": name, "input": input }
                    }
                }),
            );
            let answered = feed(
                &normalizer,
                json!({
                    "type": "user", "uuid": "u", "session_id": "s", "parent_tool_use_id": null,
                    "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_step", "content": "ok" }] },
                    "tool_use_result": result
                }),
            );
            answered.iter().filter_map(|event| Some(json::to_value(&event.as_turn_plan_updated()?.payload.plan))).collect()
        };
        plans_after("TaskCreate", json!({ "subject": "Read" }), json!({ "task": { "id": "1", "subject": "Read" } }));
        plans_after("TaskCreate", json!({ "subject": "Fix", "blockedBy": ["1"] }), json!({ "task": { "id": "2", "subject": "Fix" } }));
        let delete = |id: &str| plans_after("TaskUpdate", json!({ "taskId": id, "status": "deleted" }), json!({ "success": true, "taskId": id }));
        assert_eq!(delete("1"), [json!([{ "step": "Fix", "status": "pending" }])]);
        assert_eq!(delete("2"), [json!([])]);

        plans_after("TaskCreate", json!({ "subject": "Test" }), json!({ "task": { "id": "3", "subject": "Test" } }));
        assert_eq!(plans_after("TaskList", json!({}), json!({ "tasks": [] })), [json!([])]);
        let again = plans_after("TaskList", json!({}), json!({ "tasks": [] }));
        assert!(again.is_empty(), "a list that was empty already is no news");
    }

    /// 10: an interrupt settles the turn as interrupted without a diagnostic banner
    #[test]
    fn f10_an_interrupt_settles_the_turn_as_interrupted() {
        let events = replay_claude_fixture("10-interrupt-mid-turn.ndjson").events;
        let completed = completed_turns(&events)[0];
        assert_eq!(completed.state, RuntimeTurnState::Interrupted);
        assert!(
            completed.error_message.as_deref().is_none_or(|message| !message.starts_with("[ede_diagnostic]")),
            "the internal diagnostic must never be the user-facing message"
        );
        // The CLI's own denial of `sleep 120 && …` is a denial, not a plain failure.
        let denied = events.iter().find_map(|event| event.as_tool_denied());
        let denied = denied.expect("the CLI's silent denial must produce tool.denied");
        assert!(denied.payload.reason.as_deref().unwrap().contains("Blocked"));
        let mut items = events.iter().filter_map(|event| event.as_item_completed());
        assert!(items.any(|event| event.payload.status == Some(RuntimeItemStatus::Declined)));
    }

    /// 12: a compaction reports before/after and does not fail the turn
    #[test]
    fn f12_a_compaction_reports_before_and_after() {
        let events = replay_claude_fixture("12-compact.ndjson").events;
        let states = thread_states(&events);
        // The capture's `status: "compacting"` frame opens the phase first, so the client shows "Compacting" rather than a generic "Working"
        // for the 10.3 s the CLI spends rewriting the conversation.
        assert_eq!(states.iter().map(|payload| payload.state).collect::<Vec<_>>(), [
            RuntimeThreadState::Compacting,
            RuntimeThreadState::Compacted
        ]);
        assert_eq!(states[1].before_tokens, Some(34995));
        assert_eq!(states[1].after_tokens, Some(873));
        let summary = states[1].summary.as_deref().unwrap();
        assert!(summary.starts_with("This session is being continued from a previous conversation"));
        // `terminal_reason` is absent on the compaction result: it must not be classified from it.
        assert!(completed_turns(&events).iter().all(|turn| turn.state == RuntimeTurnState::Completed));
    }

    /// 15: a warning-level rate_limit_event carries a percentage; a plain one does not
    #[test]
    fn f15_a_warning_level_rate_limit_event_carries_a_percentage() {
        let events = replay_claude_fixture("15-rate-limits-and-usage.ndjson").events;
        // The capture holds both shapes: the unprompted `allowed` frames carry no percentage at all, while the `allowed_warning` one carries
        // `utilization: 0.98` (fixtures README observation 16 plus this capture).
        let updates: Vec<_> = events.iter().filter_map(|event| event.as_account_rate_limits_updated()).collect();
        assert_eq!(updates.len(), 1);
        let window = &updates[0].payload.limits.windows[0];
        assert_eq!(window.id, "session");
        assert_eq!(window.kind, ProviderUsageWindowKind::Session);
        assert_eq!(window.used_percent, 98.0);
        assert!(window.resets_at.is_some());
        let stale = Rc::new(Cell::new(0));
        let counter = stale.clone();
        let mut options = NormalizerOptions::new("t", fixed_clock(None), counting_ids());
        options.on_usage_limits_stale = Some(Rc::new(move || counter.set(counter.get() + 1)));
        let info = json!({ "status": "allowed", "resetsAt": 1789969200, "rateLimitType": "five_hour" });
        feed(
            &ClaudeNormalizer::new(options),
            json!({ "type": "rate_limit_event", "rate_limit_info": info, "uuid": "u", "session_id": "s" }),
        );
        assert_eq!(stale.get(), 1);
    }

    /// 16: an unknown model fails the turn with the CLI's own sentence
    #[test]
    fn f16_an_unknown_model_fails_the_turn_with_the_clis_own_sentence() {
        let events = replay_claude_fixture("16-errors.ndjson").events;
        let completed = completed_turns(&events);
        assert!(completed.len() >= 2);
        let failed = completed.iter().find(|turn| turn.state == RuntimeTurnState::Failed);
        let failed = failed.expect("the unknown-model turn must fail despite subtype: success");
        assert!(failed.error_message.as_deref().unwrap().contains("claude-does-not-exist-9"), "{:?}", failed.error_message);
        assert!(count(&events, "runtime.error") >= 1);
        // A failing Bash and a missing Read are ordinary failures, not denials.
        let items = events.iter().filter_map(|event| event.as_item_completed());
        assert!(items.filter(|event| event.payload.status == Some(RuntimeItemStatus::Failed)).count() >= 2);
    }
}

mod unknown_frame_contract {
    use super::*;

    fn init(model: &str) -> Value {
        json!({
            "type": "system",
            "subtype": "init",
            "model": model,
            "permissionMode": "default",
            "uuid": "u",
            "session_id": "s",
            "tools": [],
            "mcp_servers": [],
            "slash_commands": [],
            "skills": [],
            "plugins": [],
            "apiKeySource": "none",
            "claude_code_version": "2.1.210",
            "cwd": "/tmp",
            "output_style": "default"
        })
    }

    /// surfaces an unknown top-level message as a warning, never silently
    #[test]
    fn surfaces_an_unknown_top_level_message_as_a_warning() {
        let events = feed(
            &new_normalizer(),
            json!({ "type": "totally_new_frame", "payload": { "a": 1 }, "uuid": "u", "session_id": "s" }),
        );
        let warning = warnings(&events)[0];
        assert!(warning.contains("totally_new_frame"));
        assert!(warning.contains("is not handled"));
    }

    /// surfaces an unknown system subtype as a warning
    #[test]
    fn surfaces_an_unknown_system_subtype_as_a_warning() {
        let events = feed(
            &new_normalizer(),
            json!({ "type": "system", "subtype": "brand_new_subtype", "detail": "x", "uuid": "u", "session_id": "s" }),
        );
        assert!(warnings(&events)[0].contains("brand_new_subtype"));
    }

    /// a warning about an unknown event never carries the secrets the event holds
    #[test]
    fn a_warning_never_carries_the_events_secrets() {
        let normalizer = new_normalizer();
        for kind in [json!({ "type": "totally_new_frame" }), json!({ "type": "system", "subtype": "brand_new_subtype" })] {
            let mut frame = kind.clone();
            frame["env"] = json!({ "PLAIN": "orq-secret-1" });
            frame["accessToken"] = json!("orq-secret-2");
            let mut masked = kind;
            masked["env"] = json!({ "PLAIN": "[redacted]" });
            masked["accessToken"] = json!("[redacted]");
            let events = feed(&normalizer, frame);
            let expected = r#"is not handled: {"env":{"PLAIN":"[redacted]"},"accessToken":"[redacted]"}"#;
            assert!(warnings(&events)[0].ends_with(expected), "{:?}", warnings(&events));
            let warning = events.iter().find_map(|event| event.as_runtime_warning()).unwrap();
            assert_eq!(warning.payload.detail, Some(masked));
        }
    }

    /// consumes the undeclared wire-only frames without a warning
    #[test]
    fn consumes_the_undeclared_wire_only_frames_without_a_warning() {
        let normalizer = new_normalizer();
        for frame in [
            json!({ "type": "command_lifecycle", "command_uuid": "c", "state": "queued", "uuid": "u", "session_id": "s" }),
            json!({ "type": "system", "subtype": "vcs_state_changed", "kind": "commit", "uuid": "u", "session_id": "s" }),
            json!({ "type": "system", "subtype": "code_change_published", "provider": "github", "uuid": "u", "session_id": "s" }),
        ] {
            assert_eq!(count(&feed(&normalizer, frame.clone()), "runtime.warning"), 0, "{frame}");
        }
    }

    /// a warning never ends an active turn
    #[test]
    fn a_warning_never_ends_an_active_turn() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let events = feed(&normalizer, json!({ "type": "unknown_thing", "uuid": "u", "session_id": "s" }));
        assert_eq!(count(&events, "runtime.warning"), 1);
        assert_eq!(count(&events, "turn.completed"), 0);
        assert_eq!(normalizer.active_turn_id().as_deref(), Some("turn-1"));
    }

    /// system/init is idempotent state, not a per-turn event
    #[test]
    fn system_init_is_idempotent_state_not_a_per_turn_event() {
        let normalizer = new_normalizer();
        let first = feed(&normalizer, init("claude-sonnet-5"));
        let second = feed(&normalizer, init("claude-sonnet-5"));
        // `init` lands once per turn, so it drives no session state at all: a `ready` here would flip a running session back and forth.
        assert_eq!(event_types(&first), ["thread.started"]);
        assert_eq!(second, []);
    }

    /// a model the adapter did not ask for is reported as a reroute
    #[test]
    fn a_model_the_adapter_did_not_ask_for_is_reported_as_a_reroute() {
        let normalizer = new_normalizer();
        feed(&normalizer, init("claude-opus-4-8"));
        let events = feed(&normalizer, init("claude-haiku-4-5"));
        let rerouted = events.iter().find_map(|event| event.as_model_rerouted()).unwrap();
        assert_eq!(rerouted.payload.from_model, "claude-opus-4-8");
        assert_eq!(rerouted.payload.to_model, "claude-haiku-4-5");
    }

    /// system/status is deduped rather than emitted three times per turn
    #[test]
    fn system_status_is_deduped() {
        let normalizer = new_normalizer();
        let status = status_frame(json!({ "status": "requesting" }));
        assert_eq!(count(&feed(&normalizer, status.clone()), "session.state.changed"), 1);
        assert_eq!(feed(&normalizer, status.clone()), []);
        assert_eq!(feed(&normalizer, status), []);
    }

    /// a user message whose content is a plain string does not throw
    #[test]
    fn a_user_message_whose_content_is_a_plain_string_does_not_throw() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let message = json!({ "role": "user", "content": "This session is being continued from a previous…" });
        let events = feed(
            &normalizer,
            json!({ "type": "user", "message": message, "parent_tool_use_id": null, "session_id": "s", "uuid": "u" }),
        );
        // Only the thread-identity row.
        assert_eq!(event_types(&events), ["thread.started"]);
    }

    /// Not in the TS suite: an event with no index is a block of its own, and does not touch block 0.
    #[test]
    fn a_stream_event_without_an_index_leaves_block_0_alone() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        feed(&normalizer, stream(json!({ "type": "message_start", "message": { "id": "msg_1" } })));
        let opened = json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } });
        let opened = feed(&normalizer, stream(opened));
        assert_eq!(feed(&normalizer, stream(json!({ "type": "content_block_stop" }))), []);
        let delta = json!({ "type": "content_block_delta", "delta": { "type": "text_delta", "text": "x" } });
        let events = feed(&normalizer, stream(delta));
        assert_eq!(event_types(&events), ["item.started", "content.delta"]);
        assert_ne!(events[1].item_id, opened[opened.len() - 1].item_id);
        assert_eq!(events[1].as_content_delta().unwrap().payload.content_index, None);
    }

    /// Not in the TS suite: a parent id of another type still marks a nested frame, which waits for its owner instead of reading as the parent's.
    #[test]
    fn a_frame_whose_parent_id_is_no_string_is_never_the_parents() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let message = json!({ "id": "msg_1", "role": "assistant", "content": [{ "type": "text", "text": "sub" }] });
        let events = feed(&normalizer, json!({ "type": "assistant", "message": message, "parent_tool_use_id": 7, "uuid": "u" }));
        assert_eq!(events, []);
        assert_eq!(count(&normalizer.complete_turn(RuntimeTurnState::Completed, None, None), "content.delta"), 0);
    }
}

/// compaction bookkeeping: records the uuids a compaction preserved
#[test]
fn records_the_uuids_a_compaction_preserved() {
    let normalizer = new_normalizer();
    assert_eq!(normalizer.preserved_message_uuids(), None);
    let names = |uuids: &[&str]| Some(uuids.iter().map(|uuid| uuid.to_string()).collect::<Vec<_>>());
    for (index, (preserved, expected)) in [
        (Some(json!({ "anchor_uuid": "a", "uuids": ["a"], "all_uuids": ["a", "b"] })), names(&["a", "b"])),
        (Some(json!({ "uuids": ["y"] })), names(&["y"])),
        (Some(json!({})), None),
        (None, None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut metadata = json!({ "trigger": "manual", "pre_tokens": 100, "post_tokens": 10 });
        if let Some(preserved) = preserved {
            metadata["preserved_messages"] = preserved;
        }
        let uuid = format!("compact-{}", index + 1);
        feed(
            &normalizer,
            json!({ "type": "system", "subtype": "compact_boundary", "compact_metadata": metadata, "session_id": "s", "uuid": uuid }),
        );
        // The session checks these constraints before it forks a rewind.
        assert_eq!(normalizer.preserved_message_uuids(), expected);
    }
}

mod every_message_keeps_its_own_text_item {
    use super::*;

    /// One API message: optional thinking at index 0, then text at the next index, then the per-block frames.
    /// The CLI emits ONE complete `assistant` frame PER block, sharing message.id, each with `content: [thatBlock]`: the text block sits at array
    /// index 0 although it streamed at index 1.
    fn message(message_id: &str, text: &str, thinking: bool) -> Vec<Value> {
        let mut frames = vec![message_start(message_id)];
        let index = usize::from(thinking);
        if thinking {
            frames.extend([
                block_start(0, json!({ "type": "thinking", "thinking": "" })),
                block_delta(0, json!({ "type": "thinking_delta", "thinking": "hmm" })),
                block_stop(0),
            ]);
        }
        frames.extend([
            block_start(index, json!({ "type": "text", "text": "" })),
            block_delta(index, json!({ "type": "text_delta", "text": text })),
            block_stop(index),
            stream(json!({ "type": "message_stop" })),
        ]);
        if thinking {
            frames.push(assistant(message_id, "u", json!({ "type": "thinking", "thinking": "hmm" })));
        }
        frames.push(assistant(message_id, "u", json!({ "type": "text", "text": text })));
        frames
    }

    /// a second message whose text streams behind a thinking block again is a NEW item, not an append
    #[test]
    fn a_second_message_behind_a_thinking_block_is_a_new_item() {
        // Content indexes restart at 0 in every API message: keyed by index alone, a later message's text is appended to the turn's first item.
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let mut all = feed_all(&normalizer, &message("msg_1", "Voy a mirarlo.", true));
        // A tool round-trip in between is what makes it a second API message.
        all.extend(feed_all(&normalizer, &message("msg_2", "Diagnóstico cerrado.", true)));

        let started = item_ids(&all, is_started_message);
        assert_eq!(started.len(), 2, "one assistant item per API message");
        assert_ne!(started[0], started[1]);
        let expected = [(started[0].clone(), "Voy a mirarlo.".to_owned()), (started[1].clone(), "Diagnóstico cerrado.".to_owned())];
        let texts: Vec<_> = assistant_text(&all).into_iter().collect();
        assert_eq!(texts, expected, "each message's text lands on its own item, in order");
        assert_eq!(item_ids(&all, is_completed_message), started, "both items complete, each once");
    }

    /// holds without thinking too: two messages with text at index 0 are two items
    #[test]
    fn holds_without_thinking_too() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let mut all = feed_all(&normalizer, &message("msg_1", "First.", false));
        all.extend(feed_all(&normalizer, &message("msg_2", "Second.", false)));
        assert_eq!(item_ids(&all, is_started_message).len(), 2);
        assert_eq!(assistant_texts(&all), ["First.", "Second."], "no text is re-emitted from a snapshot and none is merged");
    }
}

/// The CLI starts a turn on its own when a background task or subagent finishes. Its first API message streams BEFORE the complete `assistant`
/// frame that opens the synthetic turn, and the CLI emits every per-block `assistant` frame before that block's `content_block_stop` (fixture
/// 07). Once the opening paragraph streamed as one item, its per-block frame minted a second one, and `result` flushed that one BELOW the final
/// summary, where the timeline took it for the turn's answer and folded the real answer away.
mod a_turn_the_cli_starts_itself {
    use super::*;

    enum Block {
        Thinking(&'static str),
        Text(&'static str),
        ToolUse(&'static str),
    }

    /// Where `api_message` splits a text block between its two deltas.
    fn halves(text: &str) -> (&str, &str) {
        text.split_at(text.len().div_ceil(2))
    }

    /// One API message in the CLI's own order: each per-block frame BEFORE its block's stop.
    fn api_message(message_id: &str, blocks: &[Block]) -> Vec<Value> {
        let block_frame = |block: Value| assistant(message_id, &format!("uuid-{message_id}"), block);
        let mut frames = vec![message_start(message_id)];
        for (index, block) in blocks.iter().enumerate() {
            match block {
                Block::Thinking(thinking) => frames.extend([
                    block_start(index, json!({ "type": "thinking", "thinking": "" })),
                    block_delta(index, json!({ "type": "thinking_delta", "thinking": thinking })),
                    block_frame(json!({ "type": "thinking", "thinking": thinking, "signature": "sig" })),
                    block_stop(index),
                ]),
                Block::Text(text) => {
                    let (head, tail) = halves(text);
                    frames.extend([
                        block_start(index, json!({ "type": "text", "text": "" })),
                        block_delta(index, json!({ "type": "text_delta", "text": head })),
                        block_delta(index, json!({ "type": "text_delta", "text": tail })),
                        block_frame(json!({ "type": "text", "text": text })),
                        block_stop(index),
                    ]);
                }
                Block::ToolUse(id) => frames.extend([
                    block_start(index, json!({ "type": "tool_use", "id": id, "name": "Bash", "input": {} })),
                    block_delta(index, json!({ "type": "input_json_delta", "partial_json": "{\"command\":\"git status\"}" })),
                    block_frame(json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": "git status" } })),
                    block_stop(index),
                ]),
            }
        }
        frames.push(stream(
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } }),
        ));
        frames.push(stream(json!({ "type": "message_stop" })));
        frames
    }

    fn tool_result(tool_use_id: &str) -> Value {
        let content = json!([{ "type": "tool_result", "tool_use_id": tool_use_id, "content": "clean", "is_error": false }]);
        json!({
            "type": "user",
            "uuid": "u",
            "session_id": "s",
            "parent_tool_use_id": null,
            "message": { "role": "user", "content": content }
        })
    }
    fn result() -> Value {
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "Goal tracking is built.",
            "stop_reason": "end_turn",
            "num_turns": 2,
            "duration_ms": 1000,
            "duration_api_ms": 900,
            "total_cost_usd": 0,
            "permission_denials": [],
            "usage": { "input_tokens": 10, "output_tokens": 10 },
            "modelUsage": {},
            "uuid": "u",
            "session_id": "s"
        })
    }

    /// The incident's turn: open with a paragraph and a tool call, then the final summary.
    fn opening_turn(mut opening: Vec<Block>) -> Vec<Value> {
        opening.push(Block::ToolUse("toolu_1"));
        let mut frames = api_message("msg_open", &opening);
        frames.push(tool_result("toolu_1"));
        frames.extend(api_message("msg_final", &[Block::Thinking("Write it up."), Block::Text("Goal tracking is built.")]));
        frames
    }

    fn thinking(events: &[RuntimeEvent]) -> Vec<(&str, Option<&str>)> {
        deltas(events, RuntimeContentStreamKind::ReasoningSummaryText)
    }
    /// `result` settles the turn; it never carries text.
    fn assert_no_text(at_result: &[RuntimeEvent]) {
        assert_eq!(count(at_result, "content.delta"), 0);
        assert!(!at_result.iter().any(is_started_message));
    }
    /// Just past the FIRST delta of block `index`: that block is mid-stream.
    fn mid_block(frames: &[Value], index: i64) -> usize {
        let is_delta = |frame: &Value| {
            json::get_str(frame, &["event", "type"]) == Some("content_block_delta")
                && json::get_int(frame, &["event", "index"]) == Some(index)
        };
        frames.iter().position(is_delta).unwrap() + 1
    }

    /// an opening message that thinks first is ONE item, closed in place, and keeps its thinking
    #[test]
    fn an_opening_message_that_thinks_first_is_one_item() {
        let normalizer = new_normalizer();
        let mut all = feed_all(
            &normalizer,
            &opening_turn(vec![Block::Thinking("Round 5 is clean."), Block::Text("All checks are now clean.")]),
        );
        let closed_before_result = item_ids(&all, is_completed_message);
        let at_result = feed(&normalizer, result());
        assert_no_text(&at_result);
        all.extend(at_result);

        let turns: IndexSet<_> =
            all.iter().filter(|event| event.as_turn_started().is_some()).map(|event| event.turn_id.clone().unwrap()).collect();
        assert_eq!(turns.len(), 1, "one synthetic turn");
        let started = item_ids(&all, is_started_message);
        assert_eq!(started.len(), 2, "one item per text block: the per-block frame joins its streamed block");
        assert_eq!(
            assistant_texts(&all),
            ["All checks are now clean.", "Goal tracking is built."],
            "each text once, in the order it was said"
        );
        assert_eq!(closed_before_result, started, "both items close at their own content_block_stop, before `result`");
        let turn_id = Some(turns[0].as_str());
        assert_eq!(
            thinking(&all),
            [("Round 5 is clean.", turn_id), ("Write it up.", turn_id)],
            "the thinking that streamed before the turn opened reaches it"
        );
    }

    /// an opening message with no thinking is closed in place, not held back to `result`
    #[test]
    fn an_opening_message_with_no_thinking_is_closed_in_place() {
        // Every delta of a text-first opening block arrives before the frame that opens the turn. Its snapshot-only item used to wait for
        // `result` and surfaced after the final summary: one copy, but out of order.
        let normalizer = new_normalizer();
        let mut all = feed_all(&normalizer, &opening_turn(vec![Block::Text("Task 7 is done; launching its review.")]));
        all.extend(feed(&normalizer, result()));

        let started = item_ids(&all, is_started_message);
        assert_eq!(started.len(), 2);
        assert_eq!(assistant_texts(&all), ["Task 7 is done; launching its review.", "Goal tracking is built."]);
        let opening_closed_at = position(&all, |event| is_completed_message(event) && event.item_id.as_ref() == Some(&started[0]));
        let final_opened_at = position(&all, |event| is_started_message(event) && event.item_id.as_ref() == Some(&started[1]));
        assert!(
            opening_closed_at.unwrap() < final_opened_at.unwrap(),
            "the opening item closes before the final message starts"
        );
    }

    /// a user turn that opens mid-message adopts the message streaming so far
    #[test]
    fn a_user_turn_that_opens_mid_message_adopts_the_message() {
        // `send_turn` can land while the CLI's own message is still thinking: the rest of that message then streams inside the user's turn, and
        // the part that streamed before it must join it rather than split from it.
        let normalizer = new_normalizer();
        let frames = api_message("msg_open", &[Block::Thinking("Round 5 is clean."), Block::Text("All checks are now clean.")]);
        let cut = frames.iter().position(|frame| json::get_str(frame, &["type"]) == Some("assistant")).unwrap();
        let mut all = feed_all(&normalizer, &frames[..cut]);
        all.extend(begin(&normalizer, "turn-user"));
        all.extend(feed_all(&normalizer, &frames[cut..]));
        all.extend(feed(&normalizer, result()));

        assert_eq!(assistant_texts(&all), ["All checks are now clean."]);
        assert_eq!(item_ids(&all, is_started_message).len(), 1);
        assert_eq!(thinking(&all), [("Round 5 is clean.", Some("turn-user"))]);
    }

    /// a user turn that auto-closes a synthetic turn mid-message keeps that message's join
    #[test]
    fn a_user_turn_that_auto_closes_a_synthetic_turn_keeps_the_join() {
        // `send_turn` settles a stale synthetic turn and opens the user's while the CLI's own message is still streaming: the rest of that message
        // streams into the user's turn. Without its stream join there, the block's per-block frame would mint a twin that `result`
        // flushes below the user's answer.
        let normalizer = new_normalizer();
        let frames = api_message("msg_open", &[Block::Text("Opening."), Block::Text("Second paragraph.")]);
        let cut = mid_block(&frames, 1);
        let mut all = feed_all(&normalizer, &frames[..cut]);
        all.extend(normalizer.complete_turn(RuntimeTurnState::Completed, None, None));
        all.extend(begin(&normalizer, "turn-user"));
        all.extend(feed_all(&normalizer, &frames[cut..]));
        all.extend(feed_all(&normalizer, &api_message("msg_final", &[Block::Text("Final answer.")])));
        let at_result = feed(&normalizer, result());
        assert_no_text(&at_result);
        all.extend(at_result);

        let (head, tail) = halves("Second paragraph.");
        assert_eq!(
            assistant_texts(&all),
            ["Opening.", head, tail, "Final answer."],
            "the block splits at the turn boundary, and nothing is said twice"
        );
    }

    /// a turn that begins while a synthetic turn is open settles that turn first, never overwrites it
    #[test]
    fn a_turn_that_begins_while_a_synthetic_turn_is_open_settles_it_first() {
        // `send_turn` looks for a stale synthetic turn BEFORE its awaits (model, mode, skill discovery); the CLI can open one during them.
        let normalizer = new_normalizer();
        let frames = api_message("msg_open", &[Block::Thinking("hmm"), Block::Text("Background task finished.")]);
        let cut = mid_block(&frames, 1);
        let mut all = feed_all(&normalizer, &frames[..cut]);
        let opened = all.iter().find(|event| event.as_turn_started().is_some());
        let synthetic_turn_id = opened.expect("the per-block frame opened a synthetic turn").turn_id.clone();
        assert!(synthetic_turn_id.is_some());
        all.extend(begin(&normalizer, "turn-user"));
        all.extend(feed_all(&normalizer, &frames[cut..]));
        all.extend(feed_all(&normalizer, &api_message("msg_final", &[Block::Text("Answer to the user.")])));
        all.extend(feed(&normalizer, result()));

        let settled_at = position(&all, |event| event.as_turn_completed().is_some() && event.turn_id == synthetic_turn_id);
        let user_opened_at =
            position(&all, |event| event.as_turn_started().is_some() && event.turn_id.as_deref() == Some("turn-user"));
        assert!(settled_at.unwrap() < user_opened_at.unwrap(), "the synthetic turn settles before the user's opens");
        let sorted = |mut ids: Vec<String>| {
            ids.sort();
            ids
        };
        assert_eq!(
            sorted(item_ids(&all, is_completed_message)),
            sorted(item_ids(&all, is_started_message)),
            "no assistant item is left open"
        );
        let (head, tail) = halves("Background task finished.");
        assert_eq!(assistant_texts(&all), [head, tail, "Answer to the user."]);
    }

    fn session_states(events: &[RuntimeEvent]) -> Vec<(RuntimeSessionState, Option<&str>, Option<&str>)> {
        let mut found = Vec::new();
        for event in events {
            if let RuntimeEventBody::SessionStateChanged(payload) = &event.body {
                found.push((payload.state, payload.reason.as_deref(), event.turn_id.as_deref()));
            }
        }
        found
    }

    /// a woken message says the session is working at its message_start, before its turn exists
    #[test]
    fn a_woken_message_says_the_session_is_working_at_its_message_start() {
        // Workflows: the first block of a woken reply can stream for many seconds (a long thinking block) before the frame that opens its
        // turn; the thread must not read idle then.
        let normalizer = new_normalizer();
        normalizer.session_state_changed(RuntimeSessionState::Ready, Some("session:started"));
        let frames = opening_turn(vec![Block::Thinking("Round 5 is clean."), Block::Text("All checks are now clean.")]);
        let first = feed_all(&normalizer, &frames[..1]);
        assert_eq!(
            session_states(&first),
            [(RuntimeSessionState::Running, Some("wake:streaming"), None)],
            "at the held message_start, with no turn"
        );
        let mut rest = feed_all(&normalizer, &frames[1..]);
        rest.extend(feed(&normalizer, result()));
        assert!(count(&rest, "turn.started") > 0, "the woken turn still opens");
        assert_eq!(
            session_states(&rest),
            [(RuntimeSessionState::Ready, Some("turn:settled"), None)],
            "no second running, one ready at the end"
        );
    }

    /// a woken message that stops with no turn opening puts the session back to ready
    #[test]
    fn a_woken_message_that_stops_with_no_turn_opening_goes_back_to_ready() {
        let normalizer = new_normalizer();
        normalizer.session_state_changed(RuntimeSessionState::Ready, Some("session:started"));
        let events = feed_all(&normalizer, &[message_start("msg_gone"), stream(json!({ "type": "message_stop" }))]);
        let states: Vec<_> = session_states(&events).into_iter().map(|(state, _, _)| state).collect();
        assert_eq!(states, [RuntimeSessionState::Running, RuntimeSessionState::Ready]);
        assert_eq!(count(&events, "turn.started"), 0);
    }

    /// a held message keeps every delta, however long its first block streams
    #[test]
    fn a_held_message_keeps_every_delta() {
        // The first block streams in full before the frame that opens the turn; Opus can think for thousands of deltas. None may be lost to a
        // frame cap; the following tool call still receives its assembled input.
        let normalizer = new_normalizer();
        let thoughts: Vec<String> = (0..12_000).map(|n| format!("t{n} ")).collect();
        let mut frames = vec![message_start("msg_long"), block_start(0, json!({ "type": "thinking", "thinking": "" }))];
        frames.extend(thoughts.iter().map(|thinking| block_delta(0, json!({ "type": "thinking_delta", "thinking": thinking }))));
        frames.extend([
            block_delta(0, json!({ "type": "signature_delta", "signature": "sig" })),
            assistant("msg_long", "uuid-msg_long", json!({ "type": "thinking", "thinking": thoughts.concat(), "signature": "sig" })),
            block_stop(0),
            block_start(1, json!({ "type": "tool_use", "id": "toolu_long", "name": "Bash", "input": {} })),
            block_delta(1, json!({ "type": "input_json_delta", "partial_json": "{\"command\":" })),
            block_delta(1, json!({ "type": "input_json_delta", "partial_json": "\"ls\"}" })),
            assistant(
                "msg_long",
                "uuid-msg_long",
                json!({ "type": "tool_use", "id": "toolu_long", "name": "Bash", "input": { "command": "ls" } }),
            ),
            block_stop(1),
        ]);
        let all = feed_all(&normalizer, &frames);

        let said: String = thinking(&all).iter().map(|(text, _)| *text).collect();
        assert_eq!(said, thoughts.concat(), "every thinking delta reaches the turn, in order");
        let rows = all.iter().filter(|event| event.item_id.as_deref() == Some("toolu_long"));
        let last = rows.filter(|event| event.as_item_started().is_some() || event.as_item_updated().is_some()).next_back().unwrap();
        let data = last.as_item_lifecycle().unwrap().payload.data.as_ref().unwrap();
        assert_eq!(data["input"], json!({ "command": "ls" }), "the tool keeps its streamed input");
    }

    /// a message that ended before any turn opened is never replayed into a later turn
    #[test]
    fn a_message_that_ended_before_any_turn_opened_is_never_replayed() {
        for end in [stream(json!({ "type": "message_stop" })), result()] {
            let normalizer = new_normalizer();
            let mut all = feed_all(&normalizer, &[
                message_start("msg_stale"),
                block_start(0, json!({ "type": "text", "text": "" })),
                block_delta(0, json!({ "type": "text_delta", "text": "Stale." })),
                end.clone(),
            ]);
            all.extend(begin(&normalizer, "turn-user"));
            all.extend(feed_all(&normalizer, &api_message("msg_fresh", &[Block::Text("Fresh.")])));
            all.extend(feed(&normalizer, result()));
            assert_eq!(assistant_texts(&all), ["Fresh."], "a message closed by {} stays out of the next turn", end["type"]);
        }
    }
}

fn status_frame(extra: Value) -> Value {
    with(json!({ "type": "system", "subtype": "status", "uuid": "u", "session_id": "s" }), extra)
}

mod a_compaction_is_a_visible_phase {
    use super::*;

    /// opens the phase on the FIRST compacting status and never re-opens it
    #[test]
    fn opens_the_phase_on_the_first_compacting_status() {
        let normalizer = new_normalizer();
        let first = feed(&normalizer, status_frame(json!({ "status": "compacting" })));
        let opened = thread_states(&first).iter().filter(|payload| payload.state == RuntimeThreadState::Compacting).count();
        assert_eq!(opened, 1, "the client learns the CLI is compacting, not merely running");
        assert_eq!(count(&first, "session.state.changed"), 1, "the session is still reported running");
        // The live capture sends six of these per compaction.
        for _ in 0..5 {
            let repeat = feed(&normalizer, status_frame(json!({ "status": "compacting" })));
            assert_eq!(repeat, [], "a repeat compacting frame changes nothing");
        }
    }

    /// a failed compaction ends the phase with the provider's own reason and warns
    #[test]
    fn a_failed_compaction_ends_the_phase_with_the_providers_own_reason() {
        let normalizer = new_normalizer();
        feed(&normalizer, status_frame(json!({ "status": "compacting" })));
        let settled = feed(
            &normalizer,
            status_frame(json!({ "status": null, "compact_result": "failed", "compact_error": "Not enough context." })),
        );
        let states = thread_states(&settled);
        let failed = states.iter().find(|payload| payload.state == RuntimeThreadState::CompactionFailed).unwrap();
        assert_eq!(failed.error.as_deref(), Some("Not enough context."));
        assert_eq!(warnings(&settled), ["Not enough context."], "and the user is told, not just the fold");
    }

    /// a successful compaction adds nothing: the boundary already reports it
    #[test]
    fn a_successful_compaction_adds_nothing() {
        let normalizer = new_normalizer();
        feed(&normalizer, status_frame(json!({ "status": "compacting" })));
        let settled = feed(&normalizer, status_frame(json!({ "status": null, "compact_result": "success" })));
        assert_eq!(count(&settled, "thread.state.changed"), 0);
        assert_eq!(count(&settled, "runtime.warning"), 0);
    }

    /// a SECOND compaction later in the same session opens the phase again
    #[test]
    fn a_second_compaction_opens_the_phase_again() {
        let normalizer = new_normalizer();
        feed(&normalizer, status_frame(json!({ "status": "compacting" })));
        feed(&normalizer, status_frame(json!({ "status": null, "compact_result": "success" })));
        feed(
            &normalizer,
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "u",
                "session_id": "s",
                "compact_metadata": { "trigger": "manual", "pre_tokens": 10, "post_tokens": 2 }
            }),
        );
        // A fresh turn's ordinary status must not be mistaken for the end of a compaction that already ended.
        feed(&normalizer, status_frame(json!({ "status": "requesting" })));
        let again = feed(&normalizer, status_frame(json!({ "status": "compacting" })));
        let opened = thread_states(&again).iter().filter(|payload| payload.state == RuntimeThreadState::Compacting).count();
        assert_eq!(opened, 1);
    }
}

mod the_context_meter_is_the_main_agents {
    use super::*;

    fn system(normalizer: &ClaudeNormalizer, extra: Value) -> Vec<RuntimeEvent> {
        feed(normalizer, with(json!({ "type": "system", "uuid": "u-1", "session_id": "s" }), extra))
    }
    fn message_delta(parent: Option<&str>, input_tokens: i64, output_tokens: i64) -> Value {
        let usage = json!({ "input_tokens": input_tokens, "output_tokens": output_tokens });
        with(
            stream(json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": usage })),
            json!({ "parent_tool_use_id": parent }),
        )
    }
    fn model_usage(input: i64, output: i64, cache_read: i64, cache_creation: i64, context_window: i64) -> Value {
        json!({
            "inputTokens": input,
            "outputTokens": output,
            "cacheReadInputTokens": cache_read,
            "cacheCreationInputTokens": cache_creation,
            "contextWindow": context_window
        })
    }
    fn settle(normalizer: &ClaudeNormalizer, usage: Value, model_usage: Value) -> Vec<RuntimeEvent> {
        let result: SDKMessage =
            json!({ "type": "result", "subtype": "success", "usage": usage, "modelUsage": model_usage }).into();
        normalizer.complete_turn(RuntimeTurnState::Completed, None, Some(&result))
    }

    /// a subagent's task_progress usage never moves the thread meter
    #[test]
    fn a_subagents_task_progress_usage_never_moves_the_meter() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        system(
            &normalizer,
            json!({
                "subtype": "task_started",
                "task_id": "a1",
                "tool_use_id": "toolu_1",
                "description": "Audit the workflows",
                "subagent_type": "Explore",
                "task_type": "local_agent"
            }),
        );
        let progress = system(
            &normalizer,
            json!({
                "subtype": "task_progress",
                "task_id": "a1",
                "tool_use_id": "toolu_1",
                "description": "Reading b.txt",
                "usage": { "total_tokens": 182_721, "tool_uses": 9, "duration_ms": 50 }
            }),
        );
        assert!(
            usages(&progress).is_empty(),
            "a subagent's cumulative total is roster data, not the thread's context size"
        );
        // The roster row still carries it.
        let row = progress.iter().find_map(|event| event.as_task_progress()).unwrap();
        assert_eq!(row.payload.usage.as_ref().unwrap().total_tokens, 182_721);

        let notification = system(
            &normalizer,
            json!({
                "subtype": "task_notification",
                "task_id": "a1",
                "tool_use_id": "toolu_1",
                "status": "completed",
                "output_file": "",
                "summary": "done",
                "usage": { "total_tokens": 210_419, "tool_uses": 12, "duration_ms": 90 }
            }),
        );
        assert!(usages(&notification).is_empty());
    }

    /// a nested stream frame's message_delta usage never moves the thread meter
    #[test]
    fn a_nested_stream_frames_usage_never_moves_the_meter() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        assert!(usages(&feed(&normalizer, message_delta(Some("toolu_1"), 120_000, 900))).is_empty());

        let own = feed(&normalizer, message_delta(None, 4_000, 100));
        let emitted = usages(&own);
        assert_eq!(emitted.len(), 1, "the main agent's own delta still reports");
        assert_eq!(emitted[0].used_tokens, 4_100);
    }

    /// a result with no assistant usage keeps the last known reading, never result.usage
    #[test]
    fn a_result_with_no_assistant_usage_keeps_the_last_known_reading() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        let opening = feed(&normalizer, message_delta(None, 4_000, 100));
        assert_eq!(usages(&opening)[0].used_tokens, 4_100);

        // The whole-turn rollup: main-loop-only and per-turn, never a context size.
        let settled = settle(
            &normalizer,
            json!({ "input_tokens": 900_000, "output_tokens": 12_000 }),
            json!({ "claude-opus-4-8[1m]": model_usage(900_000, 12_000, 40_000, 8_000, 1_000_000) }),
        );
        // `used_tokens` is unchanged, so the dedupe may swallow the row entirely; what must never happen is a jump to the turn rollup.
        assert!(usages(&settled).iter().all(|usage| usage.used_tokens == 4_100));
        assert_eq!(count(&settled, "turn.completed"), 1, "the turn still settles");
    }

    /// totalProcessedTokens is the cumulative modelUsage sum, not result.usage
    #[test]
    fn total_processed_tokens_is_the_cumulative_model_usage_sum() {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        feed(&normalizer, message_delta(None, 4_000, 100));
        let settled = settle(
            &normalizer,
            json!({ "input_tokens": 5_000, "output_tokens": 100 }),
            json!({
                "claude-opus-4-8[1m]": model_usage(40_000, 2_000, 300_000, 50_000, 1_000_000),
                "claude-haiku-4-5": model_usage(1_000, 100, 0, 0, 200_000)
            }),
        );
        let emitted = usages(&settled);
        let emitted = emitted.last().unwrap();
        assert_eq!(emitted.total_processed_tokens, Some(393_100));
        assert_eq!(emitted.max_tokens, Some(1_000_000));
    }

    /// folds an authoritative getContextUsage response through the same dedupe
    #[test]
    fn folds_an_authoritative_context_usage_response_through_the_same_dedupe() {
        let normalizer = new_normalizer();
        let response = json!({
            "categories": [{ "name": "Free space", "tokens": 1, "kind": "free" }],
            "totalTokens": 15_868,
            "maxTokens": 1_000_000,
            "rawMaxTokens": 1_000_000,
            "autoCompactThreshold": 967_000,
            "isAutoCompactEnabled": true
        });
        let first = normalizer.apply_context_usage(&response, Some("turn-1"));
        assert_eq!(event_types(&first), ["thread.token-usage.updated"]);
        assert_eq!(first[0].turn_id.as_deref(), Some("turn-1"), "the row keeps the turn it was requested for");
        let usage = usages(&first)[0];
        assert_eq!(usage.used_tokens, 15_868);
        assert_eq!(usage.max_tokens, Some(1_000_000));
        assert_eq!(usage.auto_compact_at_tokens, Some(967_000));
        assert_eq!(usage.compacts_automatically, Some(true));
        assert_eq!(normalizer.apply_context_usage(&response, Some("turn-1")), [], "the same reading is not re-emitted");
        let off = normalizer.apply_context_usage(&with(response, json!({ "isAutoCompactEnabled": false })), None);
        assert_eq!(event_types(&off).len(), 1, "only the auto-compaction verdict moved, and that is a change");
        assert_eq!(usages(&off)[0].compacts_automatically, Some(false));
        assert_eq!(off[0].turn_id, None);
    }

    /// a result's nominal per-model window never overwrites the authoritative one
    #[test]
    fn a_results_nominal_window_never_overwrites_the_authoritative_one() {
        let normalizer = new_normalizer();
        // The CLI measures its own percentage against a 200k compaction window even though the model's nominal window is 1M.
        let response = json!({
            "categories": [],
            "totalTokens": 15_868,
            "maxTokens": 1_000_000,
            "rawMaxTokens": 200_000,
            "isAutoCompactEnabled": true
        });
        normalizer.apply_context_usage(&response, None);
        assert_eq!(normalizer.last_known_context_window(), Some(200_000));

        begin(&normalizer, "turn-1");
        feed(&normalizer, message_delta(None, 20_000, 100));
        let settled = settle(
            &normalizer,
            json!({ "input_tokens": 20_000, "output_tokens": 100 }),
            json!({ "claude-opus-4-8[1m]": model_usage(20_000, 100, 0, 0, 1_000_000) }),
        );
        assert_eq!(normalizer.last_known_context_window(), Some(200_000));
        assert!(usages(&settled).iter().all(|usage| usage.max_tokens == Some(200_000)));
    }
}

mod the_compaction_marker_carries_the_summary {
    use super::*;

    const ANCHOR: &str = "63734266-3933-4b91-b49c-bcd6f2566349";
    const SUMMARY_TEXT: &str = "This session is being continued from a previous conversation that ran out of context. The summary below covers \
                                the earlier portion of the conversation.\n\n1. We fixed the composer draft.\n\nContinue the conversation from \
                                where it left off.";

    fn boundary() -> Value {
        json!({
            "type": "system",
            "subtype": "compact_boundary",
            "session_id": "s",
            "uuid": "f0c1c1a4-b94d-4fd8-8408-69993038b8f3",
            "compact_metadata": {
                "trigger": "manual",
                "pre_tokens": 34995,
                "post_tokens": 873,
                "preserved_segment": { "anchor_uuid": ANCHOR },
                "preserved_messages": { "anchor_uuid": ANCHOR, "all_uuids": ["803f7bad-6727-4953-9d2b-1809aa4fe973"] }
            }
        })
    }
    fn summary_frame() -> Value {
        json!({
            "type": "user",
            "message": { "role": "user", "content": SUMMARY_TEXT },
            "session_id": "s",
            "parent_tool_use_id": null,
            "uuid": ANCHOR,
            "timestamp": "2026-09-21T01:45:59.587Z",
            "isReplay": false,
            "isSynthetic": true
        })
    }
    /// The marker's summary, `None` when there is no marker.
    fn compaction_of(events: &[RuntimeEvent]) -> Option<Option<&str>> {
        let states = thread_states(events).into_iter();
        states.filter(|payload| payload.state == RuntimeThreadState::Compacted).map(|payload| payload.summary.as_deref()).next()
    }

    /// holds the boundary until the synthetic summary that follows it
    #[test]
    fn holds_the_boundary_until_the_synthetic_summary() {
        let normalizer = new_normalizer();
        let at_boundary = feed(&normalizer, boundary());
        assert_eq!(
            count(&at_boundary, "thread.state.changed"),
            0,
            "the marker waits one frame for the summary the CLI is about to send"
        );
        let at_summary = feed(&normalizer, summary_frame());
        assert_eq!(compaction_of(&at_summary), Some(Some(SUMMARY_TEXT)));
        assert_eq!(
            count(&at_summary, "content.delta"),
            0,
            "and the summary is never a user message: it is the marker's own body"
        );
    }

    /// flushes the marker unchanged when the next frame is something else
    #[test]
    fn flushes_the_marker_unchanged_when_the_next_frame_is_something_else() {
        let normalizer = new_normalizer();
        feed(&normalizer, boundary());
        let next = feed(&normalizer, status_frame(json!({ "status": "requesting" })));
        assert_eq!(compaction_of(&next), Some(None));
        assert!(
            position(&next, |event| event.as_thread_state_changed().is_some())
                < position(&next, |event| event.as_session_state_changed().is_some()),
            "the held marker keeps its place in front of the frame that flushed it"
        );
    }

    /// a synthetic frame that is not this boundary's anchor stays a normal frame
    #[test]
    fn a_synthetic_frame_that_is_not_the_anchor_stays_a_normal_frame() {
        let normalizer = new_normalizer();
        feed(&normalizer, boundary());
        let other = feed(&normalizer, with(summary_frame(), json!({ "uuid": "some-other-uuid" })));
        assert_eq!(compaction_of(&other), Some(None), "the anchor is the join, not the shape");
    }

    /// leaves the `<local-command-stdout>` replay frame exactly as it was
    #[test]
    fn leaves_the_local_command_stdout_replay_frame_as_it_was() {
        let normalizer = new_normalizer();
        feed(&normalizer, boundary());
        feed(&normalizer, summary_frame());
        let replay = feed(
            &normalizer,
            json!({
                "type": "user",
                "message": { "role": "user", "content": "<local-command-stdout>Compacted </local-command-stdout>" },
                "session_id": "s",
                "parent_tool_use_id": null,
                "uuid": "65dbb734-da8c-4e5c-8f36-9ac4c6211206",
                "isReplay": true
            }),
        );
        assert_eq!(replay, [], "it was never a row and still is not");
    }
}

/// No capture holds a rejected window or a refused login (fixtures README observation 16 records only `allowed` frames): these frames follow
/// the recorded `rate_limit_event` and the 16-errors failed `result` shapes.
mod account_failures_carry_a_structured_reason {
    use super::*;

    const RESETS_AT: i64 = 1789969200;

    fn iso(seconds: i64) -> String {
        rt::date::iso(seconds * 1000)
    }
    fn make() -> ClaudeNormalizer {
        let normalizer = new_normalizer();
        begin(&normalizer, "turn-1");
        normalizer
    }
    fn rate_limit(status: &str, resets_at: Option<i64>, rate_limit_type: &str) -> Value {
        let mut info = json!({
            "status": status,
            "rateLimitType": rate_limit_type,
            "overageStatus": "rejected",
            "overageDisabledReason": "out_of_credits",
            "isUsingOverage": false
        });
        if let Some(resets_at) = resets_at {
            info["resetsAt"] = json!(resets_at);
        }
        json!({ "type": "rate_limit_event", "rate_limit_info": info, "uuid": "u", "session_id": "s" })
    }
    fn rejected() -> Value {
        rate_limit("rejected", Some(RESETS_AT), "five_hour")
    }
    fn allowed() -> Value {
        rate_limit("allowed", Some(RESETS_AT), "five_hour")
    }
    fn failed_result(api_error_status: i64, sentence: Option<&str>) -> Value {
        let mut result = json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "api_error_status": api_error_status,
            "duration_ms": 1,
            "duration_api_ms": 0,
            "num_turns": 1,
            "stop_reason": "stop_sequence",
            "session_id": "s",
            "total_cost_usd": 0,
            "usage": { "input_tokens": 0, "output_tokens": 0 },
            "modelUsage": {},
            "permission_denials": [],
            "terminal_reason": "api_error",
            "uuid": "u"
        });
        if let Some(sentence) = sentence {
            result["result"] = json!(sentence);
        }
        result
    }
    fn assistant_error(error: &str) -> Value {
        json!({
            "type": "assistant",
            "error": error,
            "uuid": "a",
            "session_id": "s",
            "parent_tool_use_id": null,
            "message": { "id": "msg_err", "role": "assistant", "model": "<synthetic>", "content": [] }
        })
    }

    type Failure = (&'static str, Option<RuntimeFailureReason>, Option<String>);
    fn failures(events: &[RuntimeEvent]) -> Vec<Failure> {
        let failure = |event: &RuntimeEvent| match &event.body {
            RuntimeEventBody::RuntimeWarning(payload) => Some(("runtime.warning", payload.reason, payload.resets_at.clone())),
            RuntimeEventBody::RuntimeError(payload) => Some(("runtime.error", payload.reason, payload.resets_at.clone())),
            _ => None,
        };
        events.iter().filter_map(failure).collect()
    }
    const USAGE_LIMIT: Option<RuntimeFailureReason> = Some(RuntimeFailureReason::UsageLimit);
    const AUTH: Option<RuntimeFailureReason> = Some(RuntimeFailureReason::Auth);

    /// a rejected window's parked-turn warning is a usage limit with its reset
    #[test]
    fn a_rejected_windows_warning_is_a_usage_limit_with_its_reset() {
        assert_eq!(failures(&feed(&make(), rejected())), [("runtime.warning", USAGE_LIMIT, Some(iso(RESETS_AT)))]);
    }

    /// a window with no reset time names none
    #[test]
    fn a_window_with_no_reset_time_names_none() {
        let events = feed(&make(), rate_limit("rejected", None, "five_hour"));
        assert_eq!(failures(&events), [("runtime.warning", USAGE_LIMIT, None)]);
    }

    /// an allowed window says nothing
    #[test]
    fn an_allowed_window_says_nothing() {
        assert_eq!(failures(&feed(&make(), allowed())), []);
    }

    /// a failed result after a rejected window is a usage limit, reset = the latest window
    #[test]
    fn a_failed_result_after_a_rejected_window_is_a_usage_limit() {
        let normalizer = make();
        feed(&normalizer, rejected());
        feed(&normalizer, rate_limit("rejected", Some(RESETS_AT + 3600), "seven_day"));
        let events = feed(&normalizer, failed_result(429, Some("API Error")));
        assert_eq!(failures(&events), [("runtime.error", USAGE_LIMIT, Some(iso(RESETS_AT + 3600)))]);
    }

    /// a window that cleared no longer names the failure
    #[test]
    fn a_window_that_cleared_no_longer_names_the_failure() {
        let normalizer = make();
        feed(&normalizer, rejected());
        feed(&normalizer, allowed());
        assert_eq!(failures(&feed(&normalizer, failed_result(500, Some("API Error")))), [("runtime.error", None, None)]);
    }

    /// an assistant frame flagged rate_limit makes the failed result a usage limit
    #[test]
    fn an_assistant_frame_flagged_rate_limit_makes_the_failed_result_a_usage_limit() {
        let normalizer = make();
        feed(&normalizer, assistant_error("rate_limit"));
        // No CLI sentence: the adapter's own hint is the message.
        let events = feed(&normalizer, failed_result(429, None));
        assert_eq!(failures(&events), [("runtime.error", USAGE_LIMIT, None)]);
        let error = events.iter().find_map(|event| event.as_runtime_error()).unwrap();
        assert!(
            error.payload.message.starts_with("Claude usage limit reached."),
            "the message the legacy fallback reads is unchanged: {}",
            error.payload.message
        );
    }

    /// a 529 result is overloaded, not the account's failure
    #[test]
    fn a_529_result_is_overloaded() {
        let events = feed(&make(), failed_result(529, Some("API Error")));
        assert_eq!(failures(&events), [("runtime.error", Some(RuntimeFailureReason::Overloaded), None)]);
    }

    /// authentication_failed, and a 401 or 403, are auth
    #[test]
    fn authentication_failed_and_a_401_or_403_are_auth() {
        let normalizer = make();
        feed(&normalizer, assistant_error("authentication_failed"));
        assert_eq!(failures(&feed(&normalizer, failed_result(401, Some("API Error")))), [("runtime.error", AUTH, None)]);
        for status in [401, 403] {
            assert_eq!(failures(&feed(&make(), failed_result(status, Some("API Error")))), [("runtime.error", AUTH, None)]);
        }
    }

    /// a rejected window BETWEEN parent turns (background agents working on) still raises the usage limit, with no turn
    #[test]
    fn a_rejected_window_between_parent_turns_still_raises_the_usage_limit() {
        let normalizer = new_normalizer();
        let events = feed(&normalizer, rejected());
        assert_eq!(failures(&events), [("runtime.warning", USAGE_LIMIT, Some(iso(RESETS_AT)))]);
        let warning = events.iter().find(|event| event.as_runtime_warning().is_some()).unwrap();
        assert_eq!(warning.turn_id, None, "no turn to name");
        // A re-fire of the same window between turns is announced once.
        assert_eq!(failures(&feed(&normalizer, rejected())), []);
        // The window is still rejected when the next turn opens: its failed result names it.
        begin(&normalizer, "turn-2");
        let events = feed(&normalizer, failed_result(429, Some("API Error")));
        assert_eq!(failures(&events), [("runtime.error", USAGE_LIMIT, Some(iso(RESETS_AT)))]);
    }

    /// a window that cleared between turns is not handed to the next turn
    #[test]
    fn a_window_that_cleared_between_turns_is_not_handed_on() {
        let normalizer = new_normalizer();
        feed(&normalizer, rejected());
        feed(&normalizer, allowed());
        begin(&normalizer, "turn-2");
        assert_eq!(failures(&feed(&normalizer, failed_result(500, Some("API Error")))), [("runtime.error", None, None)]);
    }

    /// the recorded unknown-model failure names no account failure
    #[test]
    fn the_recorded_unknown_model_failure_names_no_account_failure() {
        let events = replay_claude_fixture("16-errors.ndjson").events;
        assert!(failures(&events).iter().all(|(_, reason, _)| reason.is_none()));
    }
}
