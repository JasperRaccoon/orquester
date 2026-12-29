//! Port of apps/daemon/src/agent-host/ingestion/activities.test.ts
//!
//! One case per ingestion rule: which runtime event becomes which activity row, which becomes none, and what each row carries.
use super::test_harness::{RuntimeEventOverrides, runtime_event_json};
use indexmap::IndexSet;
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HISTORICAL_RAW_SOURCE, RuntimeEventRaw, RuntimeEventRawSource, RuntimeItemStatus, ThreadActivityItem, ThreadActivityTone,
};
use rt::str16;
use serde_json::{Value, json};

fn rows_of(r#type: &str, payload: Value, overrides: RuntimeEventOverrides) -> Vec<ThreadActivityItem> {
    runtime_event_to_activities(&runtime_event_json(r#type, payload, overrides), RuntimeEventToActivitiesOptions::default())
}

fn rows(r#type: &str, payload: Value) -> Vec<ThreadActivityItem> {
    rows_of(r#type, payload, RuntimeEventOverrides::default())
}

/// The one row an event makes.
fn row_of(r#type: &str, payload: Value, overrides: RuntimeEventOverrides) -> ThreadActivityItem {
    let mut rows = rows_of(r#type, payload, overrides);
    assert_eq!(rows.len(), 1, "{type} makes one row");
    rows.remove(0)
}

fn row(r#type: &str, payload: Value) -> ThreadActivityItem {
    row_of(r#type, payload, RuntimeEventOverrides::default())
}

fn request(request_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { request_id: Some(request_id.into()), ..Default::default() }
}

fn item(item_id: &str) -> RuntimeEventOverrides {
    RuntimeEventOverrides { item_id: Some(item_id.into()), ..Default::default() }
}

/// `payload[key]`, `None` for an absent key.
fn field<'a>(row: &'a ThreadActivityItem, key: &str) -> Option<&'a Value> {
    row.payload.as_object().expect("an object payload").get(key)
}

fn text<'a>(row: &'a ThreadActivityItem, key: &str) -> Option<&'a str> {
    field(row, key).map(|value| value.as_str().expect("a string"))
}

// requestKindFromCanonicalRequestType (requestKind rewrite)

/// "${requestType} -> ${expected ?? 'unmapped'}"
#[test]
fn request_kind_from_canonical_request_type() {
    for (request_type, expected) in [
        ("command_execution_approval", Some("command")),
        ("file_read_approval", Some("file-read")),
        ("file_change_approval", Some("file-change")),
        ("apply_patch_approval", Some("file-change")),
        ("mcp_elicitation_approval", Some("mcp-elicitation")),
        ("permission_approval", Some("permission")),
        ("auth_tokens_refresh", None),
        ("unknown", None),
    ] {
        let row = row("request.opened", json!({ "requestType": request_type, "dismissible": false }));
        assert_eq!(text(&row, "requestKind"), expected, "{request_type}");
    }
}

// approvals

/// "request.opened keeps BOTH the canonical kind and the raw requestType"
#[test]
fn request_opened_keeps_both_the_canonical_kind_and_the_raw_request_type() {
    let row = row_of(
        "request.opened",
        json!({ "requestType": "exec_command_approval", "dismissible": false, "detail": "rm -rf /" }),
        RuntimeEventOverrides { turn_id: Some("turn-1".into()), ..request("req-1") },
    );
    assert_eq!(row.activity_kind, "approval.requested");
    assert_eq!(row.tone, ThreadActivityTone::Approval);

    assert_eq!(row.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(text(&row, "requestKind"), Some("command"));
    assert_eq!(text(&row, "requestType"), Some("exec_command_approval"));
    assert_eq!(text(&row, "requestId"), Some("req-1"));
    assert_eq!(field(&row, "dismissible"), Some(&json!(false)));
}

/// "request.opened carries the provider's reason onto the row, and none when it gave none"
#[test]
fn request_opened_carries_the_providers_reason_onto_the_row() {
    let explained = row_of(
        "request.opened",
        json!({
            "requestType": "command_execution_approval", "dismissible": false, "detail": "rm -rf build", "reason": "Matched an ask rule",
            "requestingAgentId": "task-1"
        }),
        request("req-1"),
    );
    assert_eq!(text(&explained, "reason"), Some("Matched an ask rule"));
    assert_eq!(text(&explained, "requestingAgentId"), Some("task-1"));
    let bare = row_of("request.opened", json!({ "requestType": "command_execution_approval", "dismissible": false }), request("req-2"));
    assert_eq!(field(&bare, "reason"), None);
}

/// "tool_user_input is dropped from BOTH request arms — it is a question, not an approval"
#[test]
fn tool_user_input_is_dropped_from_both_request_arms() {
    assert_eq!(rows("request.opened", json!({ "requestType": "tool_user_input", "dismissible": true })), []);
    assert_eq!(rows("request.resolved", json!({ "requestType": "tool_user_input" })), []);
}

/// "request.resolved carries the decision"
#[test]
fn request_resolved_carries_the_decision() {
    let row = row_of("request.resolved", json!({ "requestType": "permission_approval", "decision": "decline" }), request("req-2"));
    assert_eq!(row.activity_kind, "approval.resolved");
    assert_eq!(text(&row, "requestKind"), Some("permission"));
    assert_eq!(text(&row, "decision"), Some("decline"));
}

/// "an unmapped request type still produces a row, with no requestKind"
#[test]
fn an_unmapped_request_type_still_produces_a_row_with_no_request_kind() {
    let row = row("request.opened", json!({ "requestType": "dynamic_tool_call", "dismissible": false }));
    assert_eq!(field(&row, "requestKind"), None);
    assert_eq!(text(&row, "requestType"), Some("dynamic_tool_call"));
}

// a request the provider withdrew is the host's own cancelled row
//
// Nobody answered it: the work that asked went away (a Codex collab child's turn ended or its thread closed) or the provider resolved it
// itself. The row a Stop writes says exactly that; "Approval resolved" / "User input submitted" would say someone answered.

/// "an approval: one 'Request cancelled' row, on the turn its card rode"
#[test]
fn a_withdrawn_approval_is_one_cancelled_row_on_the_turn_its_card_rode() {
    let row = row_of(
        "request.resolved",
        json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true }),
        RuntimeEventOverrides { turn_id: Some("turn-3".into()), ..request("req-7") },
    );
    assert_eq!(row.activity_kind, "approval.resolved");
    assert_eq!(row.turn_id.as_deref(), Some("turn-3"));

    assert_eq!(row.payload, json!({ "requestId": "req-7", "decision": "cancel" }));
}

/// "a question: one 'Question cancelled' row, turnless when its card was"
#[test]
fn a_withdrawn_question_is_one_cancelled_row_turnless_when_its_card_was() {
    let row = row_of("user-input.resolved", json!({ "answers": {}, "withdrawn": true }), request("q-7"));
    assert_eq!(row.activity_kind, "user-input.resolved");
    assert_eq!(row.turn_id, None);

    assert_eq!(row.payload, json!({ "requestId": "q-7" }));
}

/// "a withdrawn tool_user_input resolution is still no row: a question closes by its own event"
#[test]
fn a_withdrawn_tool_user_input_resolution_is_still_no_row() {
    let payload = json!({ "requestType": "tool_user_input", "decision": "cancel", "withdrawn": true });
    assert_eq!(rows_of("request.resolved", payload, request("q-8")), []);
}

// item lifecycle is gated on isToolLifecycleItemType

const LIFECYCLE: [&str; 3] = ["item.started", "item.updated", "item.completed"];

/// "${itemType} produces tool.started / tool.updated / tool.completed"
#[test]
fn a_tool_item_type_produces_tool_rows() {
    for item_type in
        ["command_execution", "file_change", "mcp_tool_call", "dynamic_tool_call", "collab_agent_tool_call", "web_search", "image_view"]
    {
        let kinds = LIFECYCLE.map(|r#type| {
            rows_of(r#type, json!({ "itemType": item_type, "status": "inProgress" }), item("call-1")).first().map(|row| row.activity_kind.clone())
        });
        assert_eq!(kinds, ["tool.started", "tool.updated", "tool.completed"].map(|kind| Some(kind.to_owned())), "{item_type}");
    }
}

/// "${itemType} is dropped from the activity path"
#[test]
fn a_non_tool_item_type_is_dropped_from_the_activity_path() {
    for item_type in [
        "user_message",
        "assistant_message",
        "reasoning",
        "plan",
        "review_entered",
        "review_exited",
        "context_compaction",
        "error",
        "unknown",
    ] {
        for r#type in LIFECYCLE {
            assert_eq!(rows(r#type, json!({ "itemType": item_type })), [], "{item_type}");
        }
    }
}

/// "toolUseId is stable across a call's whole lifecycle"
#[test]
fn tool_use_id_is_stable_across_a_calls_whole_lifecycle() {
    for r#type in LIFECYCLE {
        let row = row_of(r#type, json!({ "itemType": "command_execution" }), item("call-42"));
        assert_eq!(text(&row, "toolUseId"), Some("call-42"));
    }
}

/// "agentId, parentToolUseId and status are promoted out of the payload"
#[test]
fn agent_id_parent_tool_use_id_and_status_are_promoted_out_of_the_payload() {
    let row = row_of(
        "item.completed",
        json!({ "itemType": "mcp_tool_call", "status": "failed", "agentId": "agent-7", "parentToolUseId": "parent-1" }),
        item("call-9"),
    );
    assert_eq!(row.agent_id.as_deref(), Some("agent-7"));
    assert_eq!(row.parent_tool_use_id.as_deref(), Some("parent-1"));
    assert_eq!(row.status, Some(RuntimeItemStatus::Failed));
}

/// "an item whose adapter stored only a head of its output says so on the row (`truncated`)"
#[test]
fn an_item_whose_adapter_stored_only_a_head_of_its_output_says_so_on_the_row() {
    // Codex keeps a command's output in the completion, bounded: past the bound its data holds a head, and the row must not pass it off as
    // whole.
    let cut = row_of(
        "item.completed",
        json!({ "itemType": "command_execution", "status": "completed", "data": { "item": { "aggregatedOutput": "head" } }, "truncated": true }),
        item("call-1"),
    );
    assert_eq!(field(&cut, "truncated"), Some(&json!(true)));
    let whole = row_of(
        "item.completed",
        json!({ "itemType": "command_execution", "status": "completed", "data": { "item": { "aggregatedOutput": "all" } } }),
        item("call-2"),
    );
    assert_eq!(field(&whole, "truncated"), None);
}

// token usage and compaction

/// "thread.token-usage.updated becomes context-window.updated"
#[test]
fn token_usage_becomes_context_window_updated() {
    let row = row("thread.token-usage.updated", json!({ "usage": { "usedTokens": 1200, "maxTokens": 200_000 } }));
    assert_eq!(row.activity_kind, "context-window.updated");
    assert_eq!(field(&row, "usedTokens"), Some(&json!(1200)));
    assert_eq!(field(&row, "maxTokens"), Some(&json!(200_000)));
}

/// "a negative usedTokens is dropped"
#[test]
fn a_negative_used_tokens_is_dropped() {
    assert_eq!(rows("thread.token-usage.updated", json!({ "usage": { "usedTokens": -1 } })), []);
}

/// "only the compacted thread state produces a row, and it carries the token counts"
#[test]
fn only_the_compacted_thread_state_produces_a_row_with_the_token_counts() {
    let row = row("thread.state.changed", json!({ "state": "compacted", "beforeTokens": 120_000, "afterTokens": 18_000 }));
    assert_eq!(row.activity_kind, "context-compaction");
    assert_eq!(field(&row, "beforeTokens"), Some(&json!(120_000)));
    assert_eq!(field(&row, "afterTokens"), Some(&json!(18_000)));
    for state in ["active", "idle", "archived", "closed", "error"] {
        assert_eq!(rows("thread.state.changed", json!({ "state": state })), [], "{state}");
    }
}

/// "the compaction PHASE is a row too, so a /compact turn is not a blank 'Working'"
#[test]
fn the_compaction_phase_is_a_row_too() {
    let opening = row_of("thread.state.changed", json!({ "state": "compacting" }), request("req-9"));
    assert_eq!(opening.tone, ThreadActivityTone::Info);
    assert_eq!(opening.activity_kind, "context-compaction");

    // The client renders on `payload.state`, never on the summary text.
    assert_eq!(text(&opening, "state"), Some("compacting"));
    assert_eq!(text(&opening, "requestId"), Some("req-9"));
    assert_eq!(field(&opening, "beforeTokens"), None);
}

/// "carries the provider's summary, whole, so the marker can reveal it"
#[test]
fn a_compaction_carries_the_providers_summary_whole() {
    let summary = "This session is being continued from a previous conversation.\n\n1. Fixed X.";
    let row = row(
        "thread.state.changed",
        json!({ "state": "compacted", "beforeTokens": 120_000, "afterTokens": 18_000, "summary": summary }),
    );
    // Untruncated on disk: the wire cap is the slimmer's job, and `GET …/items/:itemId` serves this.
    assert_eq!(text(&row, "summary"), Some(summary));
}

/// "a failed compaction is an error row carrying the provider's own reason"
#[test]
fn a_failed_compaction_is_an_error_row_carrying_the_providers_own_reason() {
    let row = row("thread.state.changed", json!({ "state": "compaction-failed", "error": "Not enough context to compact." }));
    assert_eq!(row.tone, ThreadActivityTone::Error);
    assert_eq!(row.activity_kind, "context-compaction");

    assert_eq!(text(&row, "state"), Some("compaction-failed"));
    assert_eq!(text(&row, "error"), Some("Not enough context to compact."));
}

// task linkage rides every row

/// `payload` and the linkage bundle.
fn linked(mut payload: Value) -> Value {
    let linkage = json!({
        "taskType": "subagent", "agentId": "agent-1", "parentAgentId": "agent-0", "toolUseId": "tool-1", "title": "Refactor", "model": "gpt-5",
        "outputFile": "/tmp/out.md"
    });
    for (key, value) in linkage.as_object().unwrap() {
        payload[key] = value.clone();
    }
    payload
}

/// "${type} carries the whole linkage bundle"
#[test]
fn a_task_row_carries_the_whole_linkage_bundle() {
    for r#type in ["task.started", "task.updated", "task.completed"] {
        let mut payload = json!({ "taskId": "task-1" });
        if r#type == "task.completed" {
            payload["status"] = json!("completed");
        }
        let rows = rows(r#type, linked(payload));
        assert_eq!(text(&rows[0], "agentKind"), Some("agent"));
        for (key, value) in linked(json!({})).as_object().unwrap() {
            assert_eq!(field(&rows[0], key), Some(value), "{type} lost {key}");
        }
    }
}

/// "task.started keeps an agent's launch prompt verbatim — never the 180-character detail cap"
#[test]
fn task_started_keeps_an_agents_launch_prompt_verbatim() {
    // Past the preview cap, leading and trailing whitespace included: the drill-in shows the prompt the agent was given, not a preview.
    let prompt = format!("  Read b.txt and report its first word.\n\n{}  ", "Context line.\n".repeat(20));
    assert!(prompt.len() > 180 && prompt.len() < 32_000);
    let row = row("task.started", linked(json!({ "taskId": "task-1", "description": "Read b.txt first word", "prompt": prompt })));
    assert_eq!(text(&row, "prompt"), Some(prompt.as_str()));
    assert_eq!(field(&row, "promptTruncated"), None, "a whole prompt is not marked cut");
    // The description is still the task's name, and still the row's detail.
    assert_eq!(text(&row, "detail"), Some("Read b.txt first word"));
}

fn prompted(prompt: &str) -> ThreadActivityItem {
    row("task.started", linked(json!({ "taskId": "task-1", "prompt": prompt })))
}

/// "task.started keeps a prompt of exactly 32_000 whole, and cuts a longer one there"
#[test]
fn task_started_keeps_a_prompt_of_exactly_32_000_whole_and_cuts_a_longer_one_there() {
    let exact = "p".repeat(32_000);
    let whole = prompted(&exact);
    assert_eq!(text(&whole, "prompt"), Some(exact.as_str()));
    assert_eq!(field(&whole, "promptTruncated"), None);

    let cut = prompted(&format!("{exact}and more"));
    assert_eq!(text(&cut, "prompt"), Some(exact.as_str()), "the head, at the cap, with no marker text inside it");
    assert_eq!(field(&cut, "promptTruncated"), Some(&json!(true)));
}

/// "task.started never cuts a prompt through a surrogate pair"
#[test]
fn task_started_never_cuts_a_prompt_through_a_surrogate_pair() {
    // The pair straddles the cap: keeping its high half would store a lone surrogate, which is no character at all.
    let row = prompted(&format!("{}😀 after", "p".repeat(32_000 - 1)));
    assert_eq!(text(&row, "prompt"), Some("p".repeat(32_000 - 1).as_str()));
    assert_eq!(field(&row, "promptTruncated"), Some(&json!(true)));

    // A pair wholly inside the cap is kept whole.
    let kept = prompted(&format!("{}😀 after", "p".repeat(32_000 - 2)));
    assert_eq!(text(&kept, "prompt"), Some(format!("{}😀", "p".repeat(32_000 - 2)).as_str()));
    assert_eq!(text(&kept, "prompt").map(str16::len), Some(32_000));
    assert_eq!(field(&kept, "promptTruncated"), Some(&json!(true)));
}

/// "task.started without a prompt, or with a blank one, has no prompt key"
#[test]
fn task_started_without_a_prompt_or_with_a_blank_one_has_no_prompt_key() {
    for prompt in [None, Some(""), Some("  \n\t ")] {
        let mut payload = linked(json!({ "taskId": "task-1" }));
        if let Some(prompt) = prompt {
            payload["prompt"] = json!(prompt);
        }
        let row = row("task.started", payload);
        assert_eq!(field(&row, "prompt"), None, "prompt {prompt:?} was written");
        assert_eq!(field(&row, "promptTruncated"), None);
    }
}

/// "task.progress splits activity and usage onto two stable ids"
#[test]
fn task_progress_splits_activity_and_usage_onto_two_stable_ids() {
    let rows = rows(
        "task.progress",
        linked(json!({ "taskId": "task-1", "description": "Reading files", "usage": { "totalTokens": 500 } })),
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "task-progress:t1:task-1");
    assert_eq!(rows[1].id, "task-usage:t1:task-1");
    assert_eq!(field(&rows[1], "usageSnapshot"), Some(&json!(true)));
    // The usage row must not carry the status, or a usage tick would blank the last meaningful state.
    assert_eq!(field(&rows[1], "status"), None);
}

/// "a usage-only task.progress produces the usage row alone"
#[test]
fn a_usage_only_task_progress_produces_the_usage_row_alone() {
    let rows = rows("task.progress", json!({ "taskId": "task-1", "description": "", "usage": { "totalTokens": 10 } }));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "task-usage:t1:task-1");
}

/// "task.completed carries a shell's exit code — a signal's negative one included"
#[test]
fn task_completed_carries_a_shells_exit_code() {
    for exit_code in [0, 2, -15] {
        let status = if exit_code == 0 { "completed" } else { "failed" };
        let row = row("task.completed", json!({ "taskId": "task-1", "taskType": "shell", "status": status, "exitCode": exit_code }));
        assert_eq!(field(&row, "exitCode"), Some(&json!(exit_code)), "exit code {exit_code}");
    }
    let unreported = row("task.completed", json!({ "taskId": "task-1", "status": "completed" }));
    assert_eq!(field(&unreported, "exitCode"), None, "no code reported, none written");
}

/// "task.completed carries the adapter's left-running marker, and only when set"
#[test]
fn task_completed_carries_the_adapters_left_running_marker_only_when_set() {
    let marked = row(
        "task.completed",
        json!({
            "taskId": "task-1", "status": "stopped", "leftRunning": true,
            "summary": "Left running when the agent host stopped — stop it from Settings → System."
        }),
    );
    assert_eq!(field(&marked, "leftRunning"), Some(&json!(true)));
    let plain = row("task.completed", json!({ "taskId": "task-1", "status": "stopped", "summary": "VITE v5.4.0 ready in 312 ms" }));
    assert_eq!(field(&plain, "leftRunning"), None);
}

// tool progress, denials and diagnostics (catch-all)

/// "parent-conversation tool.progress is ephemeral; only agent-owned heartbeats persist"
#[test]
fn only_agent_owned_tool_heartbeats_persist() {
    assert_eq!(rows("tool.progress", json!({ "toolUseId": "tu-1" })), []);
    let row = row("tool.progress", json!({ "toolUseId": "tu-1", "taskId": "task-1", "toolName": "Bash" }));
    assert_eq!(row.id, "tool-progress:t1:task-1");
    assert_eq!(row.summary, "Bash");
}

/// "a row's label and detail are never cut through a surrogate pair"
#[test]
fn a_rows_label_and_detail_are_never_cut_through_a_surrogate_pair() {
    // One pair straddles the label's cut (117 units), the other the detail's (177).
    let (head, middle) = ("w".repeat(116), "m".repeat(58));
    let row = row("runtime.warning", json!({ "message": format!("{head}😀{middle}😀 after") }));
    assert_eq!(row.summary, format!("{head}..."));
    assert_eq!(text(&row, "message"), Some(format!("{head}😀{middle}...").as_str()));
}

/// "runtime.error keeps its class; runtime.warning uses the message as the label"
#[test]
fn runtime_error_keeps_its_class_and_runtime_warning_uses_the_message_as_the_label() {
    let error = row("runtime.error", json!({ "message": "boom", "class": "provider_error" }));
    assert_eq!(error.tone, ThreadActivityTone::Error);
    assert_eq!(text(&error, "class"), Some("provider_error"));

    let warning = row("runtime.warning", json!({ "message": "unmapped frame xyz" }));
    assert_eq!(warning.tone, ThreadActivityTone::Info);
    assert_eq!(warning.summary, "unmapped frame xyz");
}

/// "an account failure's reason and reset reach the activity payload "
#[test]
fn an_account_failures_reason_and_reset_reach_the_activity_payload() {
    let error = row(
        "runtime.error",
        json!({
            "message": "Claude usage limit reached. Send the message again once the limit resets.",
            "class": "provider_error", "reason": "usage_limit", "resetsAt": "2026-09-28T22:40:00.000Z"
        }),
    );
    assert_eq!(text(&error, "reason"), Some("usage_limit"));
    assert_eq!(text(&error, "resetsAt"), Some("2026-09-28T22:40:00.000Z"));

    let warning = row("runtime.warning", json!({ "message": "Claude usage limit reached.", "reason": "auth" }));
    assert_eq!(text(&warning, "reason"), Some("auth"));
    assert_eq!(field(&warning, "resetsAt"), None);

    // A payload without the fields is exactly the row it always was.
    let plain = row("runtime.error", json!({ "message": "boom", "class": "provider_error" }));
    assert_eq!(plain.payload, json!({ "message": "boom", "class": "provider_error" }));
}

/// "hooks, plans and reroutes become rows"
#[test]
fn hooks_plans_and_reroutes_become_rows() {
    let started = row("hook.started", json!({ "hookId": "h1", "hookName": "fmt", "hookEvent": "PostToolUse" }));
    assert_eq!(started.activity_kind, "hook.started");
    let failed = row("hook.completed", json!({ "hookId": "h1", "outcome": "error", "exitCode": 2 }));
    assert_eq!(failed.tone, ThreadActivityTone::Error);
    let plan = row("turn.plan.updated", json!({ "plan": [{ "step": "a", "status": "pending" }] }));
    assert_eq!(plan.activity_kind, "turn.plan.updated");
    let rerouted = row("model.rerouted", json!({ "fromModel": "a", "toModel": "b", "reason": "quota" }));
    assert_eq!(rerouted.activity_kind, "model.rerouted");
}

/// "questions become their own rows"
#[test]
fn questions_become_their_own_rows() {
    let requested = row_of("user-input.requested", json!({ "questions": [], "dismissible": true, "responseMode": "message" }), request("q1"));
    assert_eq!(requested.activity_kind, "user-input.requested");
    assert_eq!(field(&requested, "dismissible"), Some(&json!(true)));
    let resolved = row_of("user-input.resolved", json!({ "answers": { "q": "yes" } }), request("q1"));
    assert_eq!(resolved.activity_kind, "user-input.resolved");
}

// goals

fn goal() -> Value {
    json!({ "objective": "Make CI green", "status": "active", "rounds": 2, "lastCheck": "lint still fails", "tokenBudget": null })
}

/// "one thread.goal.updated is ONE goal.updated row carrying the payload verbatim"
#[test]
fn one_goal_updated_is_one_row_carrying_the_payload_verbatim() {
    let payload = json!({ "goal": goal(), "change": "checked" });
    let row = row_of(
        "thread.goal.updated",
        payload.clone(),
        RuntimeEventOverrides { event_id: Some("re-goal".into()), turn_id: Some("turn-7".into()), ..Default::default() },
    );
    assert_eq!(row.id, "re-goal");
    assert_eq!(row.activity_kind, "goal.updated");
    assert_eq!(row.tone, ThreadActivityTone::Info);

    assert_eq!(row.turn_id.as_deref(), Some("turn-7"));
    assert_eq!(row.payload, payload);
}

/// "a goal outside a turn is turnless, and no row ever names an agent"
#[test]
fn a_goal_outside_a_turn_is_turnless_and_no_row_ever_names_an_agent() {
    let payload = json!({ "goal": null, "change": "cleared", "previous": goal() });
    let row = row_of(
        "thread.goal.updated",
        payload.clone(),
        RuntimeEventOverrides { agent_id: Some("agent-1".into()), ..Default::default() },
    );
    assert_eq!(row.turn_id, None);
    assert_eq!(row.agent_id, None);
    assert_eq!(field(&row, "agentId"), None);
    assert_eq!(row.payload, payload);
}

/// "a goal event replayed out of the provider's history produces nothing"
#[test]
fn a_goal_event_replayed_out_of_the_providers_history_produces_nothing() {
    // Adapters must not emit goal events from replayed history; ingestion refuses one anyway, so a replay can never move the goal.
    let raw = RuntimeEventRaw { source: RuntimeEventRawSource::from(HISTORICAL_RAW_SOURCE), method: None, message_type: None, payload: json!({}) };
    let overrides = RuntimeEventOverrides { raw: Some(raw), ..Default::default() };
    assert_eq!(rows_of("thread.goal.updated", json!({ "goal": goal(), "change": "restored" }), overrides), []);
}

// session-tool provenance

fn data_of(data: Value, names: Option<&IndexSet<String>>) -> Value {
    let event = runtime_event_json("item.completed", json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data }), item("call-1"));
    let options = RuntimeEventToActivitiesOptions { session_tool_names: names, ..Default::default() };
    runtime_event_to_activities(&event, options)[0].payload["data"].clone()
}

/// "marks a call to a tool the host registered, in every provider's spelling"
#[test]
fn marks_a_call_to_a_tool_the_host_registered_in_every_providers_spelling() {
    let registered = IndexSet::from(["echo".to_owned()]);
    for data in [
        json!({ "toolName": "mcp__orquester__echo" }),
        json!({ "server": "orquester", "tool": "echo" }),
        json!({ "vendorTool": "orquester__echo" }),
        json!({ "tool": "orquester-0123456789abcdef_echo" }),
    ] {
        assert_eq!(data_of(data.clone(), Some(&registered)).get("sessionTool"), Some(&json!({ "name": "echo" })), "{data}");
    }
}

/// "never marks a same-named server's other tools, nor anything without session tools"
#[test]
fn never_marks_a_same_named_servers_other_tools_nor_anything_without_session_tools() {
    let registered = IndexSet::from(["echo".to_owned()]);
    assert_eq!(data_of(json!({ "toolName": "mcp__orquester__send_message" }), Some(&registered)).get("sessionTool"), None);
    assert_eq!(data_of(json!({ "toolName": "mcp__orquester__echo" }), None).get("sessionTool"), None);
    assert_eq!(data_of(json!({ "toolName": "mcp__github__echo" }), Some(&registered)).get("sessionTool"), None);
}
