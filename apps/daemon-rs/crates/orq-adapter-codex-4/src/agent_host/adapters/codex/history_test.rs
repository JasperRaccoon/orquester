//! Port of apps/daemon/src/agent-host/adapters/codex/history.test.ts
//!
//! History projection, replayed from the REAL resume capture (`readThread`).
//!
//! `07-thread-resume-new-process.ndjson` is the capture where a second process resumes a thread and hydrates it with `thread/turns/list`. Its
//! payload is exactly what `readThread` returns, so the test feeds the recorded bytes through the projection.
use super::super::test_support::{agent_message_item, payload, read_fixture, type_of};
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{HISTORICAL_RAW_SOURCE, ProviderThreadTurnSnapshot};
use std::collections::HashMap;

/// The `thread/turns/list` result from the capture, shaped exactly as `readThread` shapes it: oldest-first, items verbatim.
fn snapshot_from_fixture() -> ThreadSnapshot {
    let mut sent: HashMap<String, String> = HashMap::new();
    let mut turns = Vec::new();
    for entry in read_fixture("07-thread-resume-new-process.ndjson") {
        let frame = &entry["frame"];
        let id = frame["id"].to_string();
        if entry["dir"] == "send" && frame["method"].is_string() && !frame["id"].is_null() {
            sent.insert(id, frame["method"].as_str().unwrap().to_owned());
            continue;
        }
        let answers_list = sent.get(&id).is_some_and(|method| method == "thread/turns/list");
        if entry["dir"] == "recv" && frame.get("method").is_none() && !frame["id"].is_null() && answers_list {
            for turn in frame["result"]["data"].as_array().into_iter().flatten() {
                turns.push(ProviderThreadTurnSnapshot {
                    id: turn["id"].as_str().unwrap().to_owned(),
                    items: turn["items"].as_array().unwrap().clone(),
                });
            }
        }
    }
    // `thread/turns/list` answers newest-first; `readThread` reverses it.
    turns.reverse();
    ThreadSnapshot { thread_id: "thread-1".to_owned(), turns }
}

fn events() -> Vec<RuntimeEventDraft> {
    project_codex_history(&snapshot_from_fixture())
}

/// The completed item rows' payloads.
fn items(events: &[RuntimeEventDraft]) -> Vec<Value> {
    events.iter().filter(|event| type_of(event) == "item.completed").map(payload).collect()
}

fn item_of(events: &[RuntimeEventDraft], item_type: &str) -> Value {
    items(events).into_iter().find(|payload| payload["itemType"] == item_type).unwrap_or_else(|| panic!("no {item_type}"))
}

fn project(items: Vec<Value>) -> Vec<RuntimeEventDraft> {
    let turn = ProviderThreadTurnSnapshot { id: "turn-1".to_owned(), items };
    project_codex_history(&ThreadSnapshot { thread_id: "t".to_owned(), turns: vec![turn] })
}

fn item_types(input: Vec<Value>) -> Vec<String> {
    items(&project(input)).iter().map(|payload| payload["itemType"].as_str().unwrap().to_owned()).collect()
}

/// The only item row's payload.
fn projected(item: Value) -> Value {
    items(&project(vec![item])).into_iter().next().expect("an item row")
}

/// "settles each turn completed and claims NO token usage"
#[test]
fn settles_each_turn_without_usage() {
    let events = events();
    let completed = payload(events.iter().find(|event| type_of(event) == "turn.completed").unwrap());
    assert_eq!(completed["state"], "completed");
    // Re-reading the thread total would charge every replayed turn the whole conversation, and `turn/completed` carries no usage on the wire.
    assert_eq!(completed["tokenUsage"]["usageStatus"], "unavailable");
    assert_eq!(completed["tokenUsage"]["hasSubagents"], false);
}

/// "projects the user message with its text as `detail`"
#[test]
fn projects_the_user_message() {
    assert_eq!(item_of(&events(), "user_message")["detail"], "Remember the codeword: pineapple-42. Reply with just: ok");
}

/// "projects the assistant message with its text as `detail`"
#[test]
fn projects_the_assistant_message() {
    // `detail` on an `item.completed` is what ingestion treats as "a snapshot standing in for deltas that never arrived".
    let assistant = item_of(&events(), "assistant_message");
    assert_eq!(assistant["detail"], "ok");
    assert_eq!(assistant["data"], json!({ "phase": "final_answer" }));
}

/// "carries the provider ids so a row groups exactly like a live one"
#[test]
fn carries_the_provider_ids() {
    let turn_id = Some(snapshot_from_fixture().turns[0].id.clone());
    let events = events();
    for event in &events {
        assert_eq!(event.turn_id, turn_id);
        assert_eq!(event.provider_refs.as_ref().unwrap().provider_turn_id, turn_id);
    }
    let items: Vec<_> = events.iter().filter(|event| type_of(event) == "item.completed").collect();
    assert!(!items.is_empty());
    for item in items {
        // `itemId` is what ingestion turns into `toolUseId`.
        assert!(item.item_id.is_some());
        assert_eq!(item.provider_refs.as_ref().unwrap().provider_item_id, item.item_id);
    }
}

/// "marks EVERY row as history so nothing reads it as live traffic"
#[test]
fn marks_every_row_as_history() {
    for event in events() {
        let raw = serde_json::to_value(event.raw.as_ref().unwrap()).unwrap();
        assert_eq!(raw["source"], HISTORICAL_RAW_SOURCE, "{}", type_of(&event));
    }
}

/// "emits nothing that could look like progress"
#[test]
fn emits_nothing_live() {
    let live = [
        "content.delta",
        "item.started",
        "item.updated",
        "tool.progress",
        "task.progress",
        "request.opened",
        "user-input.requested",
        "session.state.changed",
        "thread.token-usage.updated",
    ];
    for event in events() {
        assert!(!live.contains(&type_of(&event).as_str()), "{} is live-only", type_of(&event));
    }
}

/// "keeps tool-lifecycle items, classified on the typed discriminants"
#[test]
fn keeps_tool_lifecycle_items() {
    let types = item_types(vec![
        json!({
            "type": "commandExecution", "id": "c1", "pluginId": null, "scriptPath": null, "command": "ls -1", "cwd": "/tmp", "processId": null,
            "source": "agent", "status": "completed", "commandActions": [], "aggregatedOutput": "a.ts\n", "exitCode": 0, "durationMs": 5,
        }),
        json!({
            "type": "fileChange", "id": "f1", "changes": [{ "path": "/tmp/a", "kind": { "type": "add" }, "diff": "+x\n" }],
            "status": "completed",
        }),
        json!({
            "type": "mcpToolCall", "id": "m1", "server": "s", "tool": "t", "status": "completed", "arguments": {}, "appContext": null,
            "pluginId": null, "readOnlyHint": true, "result": null, "error": null, "durationMs": 1,
        }),
    ]);
    assert_eq!(types, ["command_execution", "file_change", "mcp_tool_call"]);
}

/// "drops the provider's internal chatter"
#[test]
fn drops_the_internal_chatter() {
    let types = item_types(vec![
        json!({ "type": "reasoning", "id": "r1", "summary": [], "content": [] }),
        json!({ "type": "plan", "id": "p1", "text": "a plan" }),
        json!({ "type": "enteredReviewMode", "id": "e1", "review": "r" }),
        json!({ "type": "exitedReviewMode", "id": "x1", "review": "r" }),
        json!({ "type": "contextCompaction", "id": "k1" }),
        json!({ "type": "hookPrompt", "id": "h1", "fragments": [] }),
        json!({ "type": "subAgentActivity", "id": "s1", "kind": "started", "agentThreadId": "a", "agentPath": "/root/x" }),
    ]);
    assert!(types.is_empty(), "a resumed transcript shows the conversation, not the internals");
}

/// "never replays an item as still running"
#[test]
fn never_replays_a_running_item() {
    // A rollout read back mid-item would otherwise put a spinner on a turn that finished days ago.
    let item = projected(json!({
        "type": "commandExecution", "id": "c1", "pluginId": null, "scriptPath": null, "command": "sleep 30", "cwd": "/tmp", "processId": null,
        "source": "agent", "status": "inProgress", "commandActions": [], "aggregatedOutput": null, "exitCode": null, "durationMs": null,
    }));
    assert_eq!(item["status"], "completed");
}

/// "preserves a declined item's status"
#[test]
fn preserves_a_declined_status() {
    let item = projected(json!({
        "type": "fileChange", "id": "f1", "changes": [{ "path": "/tmp/a", "kind": { "type": "add" }, "diff": "" }], "status": "declined",
    }));
    assert_eq!(item["status"], "declined");
}

/// "skips an empty message rather than emitting a blank row"
#[test]
fn skips_an_empty_message() {
    let types = item_types(vec![
        json!({ "type": "userMessage", "id": "u1", "clientId": null, "content": [] }),
        agent_message_item("a1", "   ", None),
    ]);
    assert!(types.is_empty());
}

/// "joins a multi-part user message and ignores non-text parts"
#[test]
fn joins_a_multi_part_user_message() {
    let user = projected(json!({
        "type": "userMessage", "id": "u1", "clientId": null,
        "content": [
            { "type": "text", "text": "look at", "text_elements": [] },
            { "type": "localImage", "path": "/tmp/a.png" },
            { "type": "text", "text": "this", "text_elements": [] },
        ],
    }));
    assert_eq!(user["detail"], "look at\nthis");
}

/// "drops the `Attached files:` block the adapter appended from a replayed prompt"
#[test]
fn drops_the_attached_files_block() {
    // The rollout keeps the text the adapter SENT, suffix included (`attachment_lines.rs`); the row is the user's own text.
    let user = projected(json!({
        "type": "userMessage", "id": "u1", "clientId": null,
        "content": [
            { "type": "text", "text": "hello\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx", "text_elements": [] },
            { "type": "localImage", "path": "/tmp/a.png" },
        ],
    }));
    assert_eq!(user["detail"], "hello");
    // A prompt that was nothing but the block is an attachment-only message, and a replay has no attachment chips to show instead: the block
    // stays.
    let alone = projected(json!({
        "type": "userMessage", "id": "u2", "clientId": null,
        "content": [{ "type": "text", "text": "Attached files:\n- q3.xlsx: /a/q3.xlsx", "text_elements": [] }],
    }));
    assert_eq!(alone["detail"], "Attached files:\n- q3.xlsx: /a/q3.xlsx");
}

/// "tolerates a malformed item instead of throwing on a corrupt rollout"
#[test]
fn tolerates_a_malformed_item() {
    assert!(item_types(vec![json!(null), json!("nonsense"), json!(42), json!({}), json!({ "type": "userMessage" })]).is_empty());
}

/// "an item that lacks a field costs its own row at most, never the history"
#[test]
fn an_item_that_lacks_a_field_costs_its_own_row() {
    let items = vec![
        json!({ "type": "userMessage", "id": "u1" }),
        json!({ "type": "agentMessage", "id": "a1", "text": null }),
        json!({ "type": "commandExecution", "id": "c1", "command": "ls", "status": "completed" }),
        json!({ "type": "userMessage", "id": "u2", "content": [null, { "type": "text" }, { "type": "text", "text": "hello" }] }),
    ];
    assert_eq!(item_types(items), ["command_execution", "user_message"]);
}

/// "an empty snapshot projects nothing at all"
#[test]
fn an_empty_snapshot_projects_nothing() {
    assert!(project_codex_history(&ThreadSnapshot { thread_id: "t".to_owned(), turns: Vec::new() }).is_empty());
}

/// "keeps turns in order across several of them"
#[test]
fn keeps_turns_in_order() {
    let turns = ["turn-1", "turn-2"].map(|id| ProviderThreadTurnSnapshot { id: id.to_owned(), items: Vec::new() }).to_vec();
    let events = project_codex_history(&ThreadSnapshot { thread_id: "t".to_owned(), turns });
    let rows: Vec<String> = events.iter().map(|event| format!("{}:{}", type_of(event), event.turn_id.as_deref().unwrap_or("undefined"))).collect();
    assert_eq!(rows, ["turn.started:turn-1", "turn.completed:turn-1", "turn.started:turn-2", "turn.completed:turn-2"]);
}
