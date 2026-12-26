//! The work a thread still has running: the definitions the fold's retention trim (`activitiesToDrop`), the host and the
//! GUI share. Which tool calls and background tasks are open, their opening rows, and how recently each was active.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::ThreadActivityTone;
use serde_json::json;

fn activity(kind: &str, payload: Value) -> ThreadActivityItem {
    ThreadActivityItem::new("a", ThreadActivityTone::Info, kind, payload, "2026-01-01T00:00:01.000Z")
}

/// A lifecycle row of the call `tool_use_id`, as ingestion writes it.
fn tool_row(kind: &str, tool_use_id: impl Into<Value>) -> ThreadActivityItem {
    let payload = json!({"itemType": "command_execution", "toolUseId": tool_use_id.into(), "title": "npm test"});
    ThreadActivityItem { tone: ThreadActivityTone::Tool, ..activity(kind, payload) }
}

/// One streamed output chunk of the call `tool_use_id` (ingestion's `emitToolOutput`).
fn chunk(tool_use_id: &str) -> ThreadActivityItem {
    let payload = json!({"toolUseId": tool_use_id, "streamKind": "command_output", "delta": "line\n"});
    ThreadActivityItem { tone: ThreadActivityTone::Tool, summary: "Tool output".into(), ..activity("tool.output", payload) }
}

/// A background task's row: a shell, stamped `agentKind: "background"` as ingestion stamps one.
fn shell_row(kind: &str, task_id: impl Into<Value>) -> ThreadActivityItem {
    activity(kind, json!({"taskId": task_id.into(), "agentKind": "background", "taskType": "local_bash", "description": "npm run dev"}))
}

fn rows(list: Vec<ThreadActivityItem>) -> Vec<Rc<ThreadActivityItem>> {
    list.into_iter()
        .enumerate()
        .map(|(n, row)| Rc::new(ThreadActivityItem { id: format!("a{}", n + 1), ..row }))
        .collect()
}

/// a closer closes a call for good: a completion or a denial, wherever it sits, and a call that only printed never opened
#[test]
fn a_closer_closes_a_call_for_good() {
    let rows = rows(vec![
        tool_row("tool.started", "done"),
        chunk("done"),
        tool_row("tool.completed", "done"),
        tool_row("tool.started", "denied"),
        tool_row("tool.denied", "denied"),
        // A late update after the completion does not reopen the call.
        tool_row("tool.completed", "late"),
        tool_row("tool.updated", "late"),
        chunk("only-chunks"),
        tool_row("tool.started", "open"),
    ]);
    let open: Vec<_> = open_work_of(&rows).calls.into_iter().map(|call| call.tool_use_id).collect();
    assert_eq!(open, ["open"]);
}

/// blank ids are ignored, and so is a row whose payload is not a record
#[test]
fn blank_ids_and_odd_payloads_are_ignored() {
    let rows = rows(vec![
        tool_row("tool.started", ""),
        tool_row("tool.started", "   "),
        activity("tool.started", json!({"itemType": "command_execution", "title": "npm test"})),
        tool_row("tool.started", 42),
        shell_row("task.started", ""),
        shell_row("task.started", "  "),
        shell_row("task.started", Value::Null),
        activity("tool.started", Value::Null),
        activity("tool.started", json!(["c1"])),
        activity("task.started", json!("sh1")),
        ThreadActivityItem { agent_id: Some(String::new()), ..chunk("c9") },
    ]);
    assert_eq!(open_work_of(&rows), OpenWork::default());
    assert_eq!(open_work_of(&[]), OpenWork::default());
}

/// Rust only: the positions and rows of an open call and task, first and newest openers and owned rows included.
#[test]
fn an_open_unit_names_its_opening_row_and_last_activity() {
    let owned = |row: ThreadActivityItem| ThreadActivityItem { agent_id: Some("sh1".into()), ..row };
    let rows = rows(vec![
        owned(chunk("x")),
        activity("task.started", json!({"taskId": "sh1", "agentKind": "agent"})),
        shell_row("task.started", "sh1"),
        shell_row("task.started", "sh1"),
        tool_row("tool.started", "c1"),
        tool_row("tool.updated", "c1"),
        chunk("c1"),
        owned(activity("content", Value::Null)),
        shell_row("task.started", "over"),
        shell_row("task.completed", "over"),
    ]);
    let call = OpenCall { tool_use_id: "c1".into(), opening: rows[4].clone(), opening_index: 4, latest_lifecycle: rows[5].clone(), last_active_index: 6 };
    let task = OpenBackgroundTask { task_id: "sh1".into(), start: rows[2].clone(), start_index: 2, last_active_index: 7 };
    assert_eq!(open_work_of(&rows), OpenWork { calls: vec![call], tasks: vec![task] });
}
