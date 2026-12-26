//! Port of apps/daemon/src/agent-host/orchestration/leftover-work.test.ts
//!
//! What a host start closes of the work a dead process left open: which requests, calls and tasks the folded window still shows pending or
//! running, and the rows that end each one, shaped as the adapters' own teardown writes them, in the class of the row that opened it; and what
//! it leaves: a message-mode question, a message still streaming. And the launch ids an older host never wrote on an OpenCode or Codex agent's
//! start ([`legacy_launch_starts`]): which agents get one, and that the new row preserves the roster's order.
use super::{LeftoverClosing, LeftoverWorkInput, legacy_launch_starts, leftover_work_closings};
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, OpenWork, RosterOptions, RuntimeSubagent, ThreadActivityItem, ThreadFoldState, apply_domain_event, fold_subagent_activities,
    fold_thread, open_work_of, slim_activity_payload,
};
use rt::json::{self, Value};
use rt::date;
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

const AT: &str = "2026-09-24T10:00:00.000Z";
const NOW: &str = "2026-09-24T12:00:00.000Z";

/// An event before the store numbers it: [`sequenced`] assigns the seq, in order.
fn event(kind: &str, payload: Value) -> DomainEvent {
    json::from_value(json!({
        "seq": 0, "eventId": format!("e-{kind}"), "threadId": "thread-lw", "type": kind, "payload": payload, "occurredAt": AT, "commandId": null,
        "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
fn sequenced(events: Vec<DomainEvent>, after: i64) -> impl Iterator<Item = DomainEvent> {
    events.into_iter().zip(after + 1..).map(|(mut event, seq)| {
        event.seq = seq;
        event
    })
}
fn created_as(adapter: &str) -> DomainEvent {
    let payload = json!({
        "projectPath": "/work/project", "cwd": "/work/project", "title": "Leftovers", "adapter": adapter, "refId": adapter, "accountId": "acc1",
        "home": "account", "modelSelection": { "model": "test-model" }, "runtimeMode": "approval-required",
    });
    event("thread.created", payload)
}
/// `{ ...value, ...over }`.
fn spread(mut value: Value, over: &Value) -> Value {
    json::spread(value.as_object_mut().unwrap(), over);
    value
}
/// An activity row as ingestion writes it; `over` sets the envelope (owner, turn, tone).
fn row_with(id: &str, activity_kind: &str, payload: Value, over: Value) -> DomainEvent {
    let activity = json!({
        "kind": "activity", "id": id, "tone": if activity_kind.starts_with("tool.") { "tool" } else { "info" }, "activityKind": activity_kind,
        "summary": activity_kind, "payload": payload, "turnId": null, "createdAt": AT, "updatedAt": AT,
    });
    event("thread.activity-appended", json!({ "activity": spread(activity, &over) }))
}
fn row(id: &str, activity_kind: &str, payload: Value) -> DomainEvent {
    row_with(id, activity_kind, payload, json!({}))
}
/// A row of `turn-1`.
fn turn_1_row(id: &str, activity_kind: &str, payload: Value) -> DomainEvent {
    row_with(id, activity_kind, payload, json!({ "turnId": "turn-1" }))
}
fn user_said(message_id: &str, text: &str) -> DomainEvent {
    let payload = json!({ "messageId": message_id, "role": "user", "text": text, "streaming": false, "turnId": null });
    event("thread.message-sent", payload)
}
fn session_set(status: &str, active_turn_id: Option<&str>) -> DomainEvent {
    event("thread.session-set", json!({ "session": { "status": status, "activeTurnId": active_turn_id } }))
}
/// A started turn, as the host writes one: the prompt, its pending row, the adopted provider id.
fn turn(turn_id: &str) -> Vec<DomainEvent> {
    let message_id = format!("user:{turn_id}");
    vec![
        user_said(&message_id, &format!("prompt for {turn_id}")),
        event("thread.turn-start-requested", json!({ "turnId": null, "messageId": message_id, "interactionMode": "default" })),
        session_set("running", Some(turn_id)),
    ]
}
/// `[...turn("turn-1"), ...events]`.
fn in_turn_1(events: Vec<DomainEvent>) -> Vec<DomainEvent> {
    let mut all = turn("turn-1");
    all.extend(events);
    all
}
fn fold_as(adapter: &str, mut events: Vec<DomainEvent>) -> ThreadFoldState {
    events.insert(0, created_as(adapter));
    fold_thread(sequenced(events, 0))
}
fn fold_of(events: Vec<DomainEvent>) -> ThreadFoldState {
    fold_as("claude", events)
}
/// `prefix-1`, `prefix-2`, …
fn counter(prefix: &'static str) -> impl Fn() -> String {
    let next = Cell::new(0);
    move || {
        next.set(next.get() + 1);
        format!("{prefix}-{}", next.get())
    }
}
fn closings_of(state: &ThreadFoldState) -> Vec<LeftoverClosing> {
    leftover_work_closings(state, LeftoverWorkInput::new(NOW, &counter("closing")))
}
fn applied_rows<'a>(state: &ThreadFoldState, activities: impl IntoIterator<Item = &'a ThreadActivityItem>) -> ThreadFoldState {
    let events = activities.into_iter().map(|activity| event("thread.activity-appended", json!({ "activity": activity }))).collect();
    sequenced(events, state.seq).fold(state.clone(), |state, event| apply_domain_event(state, &event))
}
/// The closings folded onto `state`, as `commit` folds what the store appended.
fn applied(state: &ThreadFoldState, closings: &[LeftoverClosing]) -> ThreadFoldState {
    applied_rows(state, closings.iter().map(|closing| &closing.activity))
}
/// A `tool.updated` row as ingestion stores one: already slimmed (§5.6).
fn stored_update(id: &str, payload: Value) -> DomainEvent {
    let payload = slim_activity_payload(&payload).into_owned();
    row_with(id, "tool.updated", payload, json!({ "turnId": "turn-1", "status": "inProgress" }))
}
/// `state` rewound to its first `turn_count` started turns (§5.5).
fn rewound(state: &ThreadFoldState, turn_count: i64) -> ThreadFoldState {
    let mut reverted = event("thread.reverted", json!({ "turnCount": turn_count }));
    reverted.seq = state.seq + 1;
    apply_domain_event(state.clone(), &reverted)
}
fn keys(closings: &[LeftoverClosing]) -> Vec<&str> {
    closings.iter().map(|closing| closing.key.as_str()).collect()
}
fn payloads(closings: &[LeftoverClosing]) -> Vec<&Value> {
    closings.iter().map(|closing| &closing.activity.payload).collect()
}
/// Titles remain user data; generated explanatory prose is not a storage contract.
fn without_presentation(activity: &ThreadActivityItem) -> Value {
    let mut value = json::to_value(activity);
    value.as_object_mut().unwrap().remove("summary");
    value["payload"].as_object_mut().unwrap().remove("detail");
    value
}
fn roster(state: &ThreadFoldState) -> Vec<Rc<RuntimeSubagent>> {
    fold_subagent_activities(&state.activities, RosterOptions { session_live: Some(true) })
}
fn statuses(state: &ThreadFoldState) -> Value {
    roster(state).iter().map(|agent| (agent.id.clone(), json::to_value(&agent.status))).collect()
}

// leftoverWorkClosings — what a dead process left open

/// closes every open call `failed`, with its latest lifecycle row's item type, title, turn, owner and data
#[test]
fn closes_every_open_call_failed() {
    let running = |payload: Value| {
        let parent =
            json!({ "itemType": "command_execution", "toolUseId": "toolu_parent", "status": "inProgress", "title": "Bash" });
        spread(parent, &payload)
    };
    let in_progress = json!({ "turnId": "turn-1", "status": "inProgress" });
    let edit = json!({ "toolName": "Edit", "input": { "file_path": "/work/project/a.ts" } });
    let state = fold_of(vec![
        // A parent call the provider was running: its start, then its input.
        row_with("p-start", "tool.started", running(json!({ "data": { "toolName": "Bash", "input": {} } })), in_progress.clone()),
        row_with("p-update", "tool.updated", running(json!({ "data": { "toolName": "Bash", "input": { "command": "npm test" } } })), in_progress),
        // A subagent's call, between parent turns, nested under the call that launched it.
        row_with(
            "a-start",
            "tool.started",
            json!({
                "itemType": "file_change", "toolUseId": "toolu_agent_call", "status": "inProgress", "title": "Edit", "agentId": "agent-1",
                "parentToolUseId": "toolu_launch", "data": edit,
            }),
            json!({ "agentId": "agent-1", "parentToolUseId": "toolu_launch" }),
        ),
        // Calls that are over: a completion or a denial closes one for good.
        row("done-start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": "toolu_done", "title": "ls" })),
        row(
            "done-end",
            "tool.completed",
            json!({ "itemType": "command_execution", "toolUseId": "toolu_done", "status": "completed", "title": "ls" }),
        ),
        row("denied-start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": "toolu_denied", "title": "rm" })),
        row("denied-end", "tool.denied", json!({ "toolName": "Bash", "toolUseId": "toolu_denied" })),
    ]);

    let closings = closings_of(&state);
    assert_eq!(keys(&closings), ["call:toolu_parent", "call:toolu_agent_call"]);
    assert_eq!(
        without_presentation(&closings[0].activity),
        json!({
            "kind": "activity",
            "id": "closing-1",
            "tone": "tool",
            "activityKind": "tool.completed",
            "payload": {
                "itemType": "command_execution",
                "toolUseId": "toolu_parent",
                "status": "failed",
                "title": "Bash",
                "data": { "toolName": "Bash", "input": { "command": "npm test" } },
            },
            "turnId": "turn-1",
            "status": "failed",
            "createdAt": NOW,
            "updatedAt": NOW,
        })
    );
    // The owner rides the row AND its payload, as ingestion stamps an item's: the closer lands in the agent's own window, beside the call it
    // ends.
    assert_eq!(
        without_presentation(&closings[1].activity),
        json!({
            "kind": "activity",
            "id": "closing-2",
            "tone": "tool",
            "activityKind": "tool.completed",
            "payload": {
                "itemType": "file_change",
                "toolUseId": "toolu_agent_call",
                "status": "failed",
                "title": "Edit",
                "data": edit,
                "agentId": "agent-1",
                "parentToolUseId": "toolu_launch",
            },
            "turnId": null,
            "agentId": "agent-1",
            "parentToolUseId": "toolu_launch",
            "status": "failed",
            "createdAt": NOW,
            "updatedAt": NOW,
        })
    );
}

/// keeps a crash-closed Claude call's command, unmarked: no Load full output, no outputItemId
#[test]
fn keeps_a_claude_calls_command_unmarked() {
    // Claude's start names the call before its input streamed; every update is stored slimmed, its input projected to the command: cut, but it
    // holds no output: nothing more than this is anywhere to read.
    let bash = |detail: &str, input: Value| {
        json!({
            "itemType": "command_execution", "toolUseId": "toolu_c", "status": "inProgress", "title": "Command run", "detail": detail,
            "data": { "toolName": "Bash", "input": input },
        })
    };
    let start = bash("Bash: {}", json!({}));
    let state = fold_of(in_turn_1(vec![
        row_with("c-start", "tool.started", start, json!({ "turnId": "turn-1", "status": "inProgress" })),
        stored_update("c-update", bash("Bash: npm test", json!({ "command": "npm test" }))),
    ]));
    let payload = &closings_of(&state)[0].activity.payload;
    assert_eq!(payload["data"], json!({ "command": "npm test", "toolName": "Bash" }), "the update's data, all there is");
    assert!(payload.get("truncated").is_none());
}

/// `[toolUseId, data, "truncated" in payload]` of each closer.
fn data_of(closings: &[LeftoverClosing]) -> Vec<(Value, Value, bool)> {
    let of = |payload: &Value| (payload["toolUseId"].clone(), payload["data"].clone(), payload.get("truncated").is_some());
    payloads(closings).into_iter().map(of).collect()
}

/// never passes a cut output for whole: it takes the opening row's whole data instead, unmarked
#[test]
fn never_passes_a_cut_output_for_whole() {
    // Grok's update carries its output cut to a one-line `rawOutput` preview; its first frame, stored whole, names the command and holds no
    // output.
    let first_frame = json!({
        "toolUseId": "call-grok", "kind": "execute", "command": "npm test", "vendorTool": "bash", "readOnly": false,
        "rawInput": { "command": "npm test" },
    });
    let grok = |data: Value| {
        json!({
            "itemType": "command_execution", "toolUseId": "call-grok", "status": "inProgress", "title": "Run npm test", "detail": "npm test",
            "data": data,
        })
    };
    // A Claude call whose result the host wrote but not its completion (the two ship in one append unless the update's 50 ms coalescing window
    // ran out first) is the same shape: its update holds the result's preview.
    let claude = |detail: &str, data: Value| {
        json!({
            "itemType": "command_execution", "toolUseId": "toolu_r", "status": "inProgress", "title": "Command run", "detail": detail,
            "data": data,
        })
    };
    let output = json!({ "rawOutput": { "content": "PASS a.test.ts\nPASS b.test.ts\n" } });
    let result = json!({
        "toolName": "Bash", "input": { "command": "cat out.txt" },
        "result": { "type": "tool_result", "tool_use_id": "toolu_r", "content": "done\n" },
    });
    let state = fold_of(in_turn_1(vec![
        turn_1_row("g-start", "tool.started", grok(first_frame.clone())),
        stored_update("g-update", grok(spread(first_frame.clone(), &output))),
        turn_1_row("r-start", "tool.started", claude("Bash: {}", json!({ "toolName": "Bash", "input": {} }))),
        stored_update("r-update", claude("Bash: cat out.txt", result)),
    ]));
    let expected = [("call-grok", first_frame), ("toolu_r", json!({ "toolName": "Bash", "input": {} }))];
    assert_eq!(data_of(&closings_of(&state)), expected.map(|(id, data)| (json!(id), data, false)));
}

/// keeps a cut output marked when no row holds whole data: the cut copy, with its truncated
#[test]
fn keeps_a_cut_output_marked() {
    let cut_output = |id: &str, tool_use_id: &str| {
        let data = json!({
            "toolUseId": tool_use_id, "kind": "execute", "command": "npm test",
            "rawOutput": { "content": "PASS a.test.ts\nPASS b.test.ts\n" },
        });
        let payload = json!({
            "itemType": "command_execution", "toolUseId": tool_use_id, "status": "inProgress", "title": "Run npm test", "detail": "npm test",
            "data": data,
        });
        stored_update(id, payload)
    };
    let state = fold_of(in_turn_1(vec![
        // Its start holds no data at all…
        turn_1_row("n-start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": "call-bare", "title": "Run npm test" })),
        cut_output("n-update", "call-bare"),
        // …or the window holds no row of it but the cut update (its opening row past retention's cap).
        cut_output("o-update", "call-only-cut"),
    ]));
    let closings = closings_of(&state);
    let marked: Vec<_> =
        payloads(&closings).into_iter().map(|payload| json!([payload["toolUseId"], payload["data"]["rawOutput"], payload["truncated"]])).collect();
    let preview = json!({ "content": "PASS a.test.ts" });
    assert_eq!(marked, [json!(["call-bare", preview, true]), json!(["call-only-cut", preview, true])]);
}

/// carries whole data as it is — the latest row's, else the opening row's — unmarked
#[test]
fn carries_whole_data_as_it_is() {
    let call = |id: &str, kind: &str, tool_use_id: &str, data: Value| {
        let payload = json!({ "itemType": "command_execution", "toolUseId": tool_use_id, "title": "Bash" });
        turn_1_row(id, kind, if data.is_null() { payload } else { spread(payload, &json!({ "data": data })) })
    };
    let state = fold_of(in_turn_1(vec![
        call("w-start", "tool.started", "call-whole", json!({ "command": "ls" })),
        call("w-update", "tool.updated", "call-whole", json!({ "command": "ls -la" })),
        call("s-start", "tool.started", "call-start", json!({ "command": "pwd" })),
        call("s-update", "tool.updated", "call-start", Value::Null),
    ]));
    let expected = [("call-whole", "ls -la"), ("call-start", "pwd")];
    assert_eq!(data_of(&closings_of(&state)), expected.map(|(id, command)| (json!(id), json!({ "command": command }), false)));
}

/// keeps a crash-closed file change's files: its latest lifecycle row's changedFiles ride the closer
#[test]
fn keeps_a_file_changes_files() {
    // Codex names the patch whole on its start; every `item/fileChange/patchUpdated` is an update, stored slimmed: its data projected to `{}`,
    // its files promoted to the top-level `changedFiles` the GUI and the MCP read.
    let changes = json!([
        { "path": "/work/project/a.ts", "kind": { "type": "update", "move_path": null }, "diff": "@@ -1 +1 @@\n-a\n+b\n" },
        { "path": "/work/project/b.ts", "kind": { "type": "add" }, "diff": "b\n" },
    ]);
    let start = json!({
        "itemType": "file_change", "toolUseId": "call-patch", "status": "inProgress", "title": "Edit a.ts, b.ts", "data": { "changes": changes },
    });
    let update = json!({
        "itemType": "file_change", "toolUseId": "call-patch", "status": "inProgress",
        "data": { "threadId": "codex-thread", "turnId": "turn-1", "itemId": "call-patch", "changes": changes },
    });
    let state = fold_of(in_turn_1(vec![
        row_with("f-start", "tool.started", start, json!({ "turnId": "turn-1", "status": "inProgress" })),
        stored_update("f-update", update),
    ]));
    let files = json!(["/work/project/a.ts", "/work/project/b.ts"]);
    let stored = &state.activities.iter().find(|activity| activity.id == "f-update").unwrap().payload;
    assert_eq!((&stored["data"], &stored["changedFiles"]), (&json!({}), &files), "the update as ingestion stores it");

    let payload = &closings_of(&state)[0].activity.payload;
    assert_eq!(payload["changedFiles"], files, "the closer lists the files");
    assert!(payload.get("truncated").is_none(), "its data holds no cut output: no Load full output");
}

/// names a crash-closed file change's files when only its closer can: its opening row gone from the window
#[test]
fn names_the_files_when_only_the_closer_can() {
    // Retention dropped the start (past the open-work caps): the window holds the stored update alone, and a snapshot read drops that too once
    // the closer supersedes it: the closer is all the GUI and the MCP read.
    let changes = json!([{ "path": "/work/project/a.ts", "kind": { "type": "add" }, "diff": "a\n" }]);
    let update = json!({
        "itemType": "file_change", "toolUseId": "call-patch", "status": "inProgress",
        "data": { "threadId": "codex-thread", "turnId": "turn-1", "itemId": "call-patch", "changes": changes },
    });
    let state = fold_of(in_turn_1(vec![stored_update("f-update", update)]));
    assert_eq!(closings_of(&state)[0].activity.payload["changedFiles"], json!(["/work/project/a.ts"]));
}

/// leaves alone an open call no row of the window anchors — what a rewind left of an adopted call — and closes one a row anchors
#[test]
fn leaves_alone_an_unanchored_call() {
    // A log written before 2026-09-28: a Claude parent call registered while no turn was open wrote its start and an early input update with no
    // turn and no owner. The next turn adopted the call with one update on it, and a rewind of that turn takes that update and the call's
    // completion with it: what is left is open, and no view shows it. A closer would anchor it and bring it back, failed.
    let woken = |input: Value| {
        json!({
            "itemType": "command_execution", "toolUseId": "toolu_woken", "status": "inProgress", "title": "Command run",
            "data": { "toolName": "Bash", "input": input },
        })
    };
    let state = fold_of(in_turn_1(vec![
        session_set("ready", None),
        row_with("w-start", "tool.started", woken(json!({})), json!({ "status": "inProgress" })),
        row_with("w-update", "tool.updated", woken(json!({ "command": "cat out.txt" })), json!({ "status": "inProgress" })),
        // The same turnless start, but another row of the call names a turn…
        row("t-start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": "toolu_turned", "title": "Bash" })),
        turn_1_row("t-chunk", "tool.output", json!({ "toolUseId": "toolu_turned", "streamKind": "command_output", "delta": "x\n" })),
        // …or an agent owns it, on the payload, where the views read it too.
        row(
            "o-start",
            "tool.started",
            json!({ "itemType": "command_execution", "toolUseId": "toolu_owned", "title": "Bash", "agentId": "agent-1" }),
        ),
    ]));
    let open: Vec<String> = open_work_of(&state.activities).calls.into_iter().map(|call| call.tool_use_id).collect();
    assert_eq!(open, ["toolu_woken", "toolu_turned", "toolu_owned"], "all three read open");
    assert_eq!(keys(&closings_of(&state)), ["call:toolu_turned", "call:toolu_owned"]);
}

/// stops every task the roster shows active — any agent kind — and leaves an idle or a settled one alone
#[test]
fn stops_every_active_task() {
    let state = fold_of(vec![
        // A background shell the parent launched.
        turn_1_row(
            "shell-start",
            "task.started",
            json!({
                "taskId": "shell-1", "detail": "npm run dev", "agentKind": "background", "taskType": "local_bash", "title": "npm run dev",
                "toolUseId": "toolu_shell",
            }),
        ),
        // A subagent, and one it launched, whose rows sit in the first one's window.
        turn_1_row(
            "agent-start",
            "task.started",
            json!({
                "taskId": "agent-1", "detail": "Explore the repo", "agentKind": "agent", "taskType": "local_agent", "title": "Explore the repo",
                "role": "Explore", "toolUseId": "toolu_launch",
            }),
        ),
        row_with(
            "nested-start",
            "task.started",
            json!({
                "taskId": "agent-2", "detail": "Read the tests", "agentKind": "agent", "taskType": "local_agent", "agentId": "agent-1",
                "title": "Read the tests", "toolUseId": "toolu_nested",
            }),
            json!({ "agentId": "agent-1" }),
        ),
        // Its latest row carries the bundle as it now stands: a newer title.
        row_with(
            "nested-progress",
            "task.progress",
            json!({
                "taskId": "agent-2", "title": "Read the tests again", "detail": "Reading a.test.ts", "agentKind": "agent",
                "taskType": "local_agent", "agentId": "agent-1", "toolUseId": "toolu_nested",
            }),
            json!({ "id": "task-progress:agent-2", "agentId": "agent-1" }),
        ),
        // Grok's `waiting`, and a task first seen `pending`: active, as the roster reads them.
        row("waiting", "task.progress", json!({ "taskId": "grok-1", "status": "waiting", "agentKind": "agent", "title": "Grok helper" })),
        row("pending", "task.updated", json!({ "taskId": "queued-1", "status": "pending", "agentKind": "background", "title": "Queued" })),
        // A Codex child whose turn finished: idle, resumable, never stopped.
        row(
            "codex-start",
            "task.started",
            json!({ "taskId": "codex-child", "agentKind": "agent", "title": "Reviewer", "toolUseId": "codex-run:t1" }),
        ),
        row("codex-idle", "task.updated", json!({ "taskId": "codex-child", "status": "idle", "agentKind": "agent" })),
        // Settled work.
        row("done-start", "task.started", json!({ "taskId": "done-1", "agentKind": "agent", "taskType": "local_agent", "title": "Done" })),
        row("done-end", "task.completed", json!({ "taskId": "done-1", "status": "completed", "agentKind": "agent" })),
    ]);

    let closings = closings_of(&state);
    assert_eq!(keys(&closings), ["task:shell-1", "task:agent-1", "task:agent-2", "task:grok-1", "task:queued-1"]);
    let [shell, agent, nested, waiting, pending] = &closings[..] else { panic!() };
    assert_eq!(
        without_presentation(&shell.activity),
        json!({
            "kind": "activity",
            "id": "closing-1",
            "tone": "info",
            "activityKind": "task.completed",
            "payload": {
                "taskId": "shell-1",
                "status": "stopped",
                "agentKind": "background",
                "taskType": "local_bash",
                "title": "npm run dev",
                "toolUseId": "toolu_shell",
            },
            // Its start's turn: a rewind keeps or drops the two together.
            "turnId": "turn-1",
            "createdAt": NOW,
            "updatedAt": NOW,
        })
    );
    // An agent's stop is an anchor retention never drops, like its start.
    assert_eq!(agent.activity.payload["agentKind"], "agent");
    assert_eq!(agent.activity.payload["role"], "Explore");
    // The nested agent's closer is its owner's row, carrying the bundle of its latest row, so the roster's title does not move back.
    assert_eq!(nested.activity.agent_id.as_deref(), Some("agent-1"));
    assert_eq!(
        nested.activity.payload,
        json!({
            "taskId": "agent-2",
            "status": "stopped",
            "agentKind": "agent",
            "taskType": "local_agent",
            "agentId": "agent-1",
            "title": "Read the tests again",
            "toolUseId": "toolu_nested",
        })
    );
    assert_eq!(waiting.activity.payload["taskId"], "grok-1");
    assert_eq!(pending.activity.payload["agentKind"], "background");

    // Folded on, nothing reads active any more: the idle child still idle, the settled one still settled.
    let after = applied(&state, &closings);
    let expected = json!({
        "shell-1": "interrupted",
        "agent-1": "interrupted",
        "agent-2": "interrupted",
        "grok-1": "interrupted",
        "queued-1": "interrupted",
        "codex-child": "idle",
        "done-1": "completed",
    });
    assert_eq!(statuses(&after), expected);
    assert_eq!(roster(&after).iter().find(|agent| agent.id == "agent-2").unwrap().title, "Read the tests again");
}

/// closes a background shell's item before its task, as the adapters do
#[test]
fn closes_a_shells_item_before_its_task() {
    let data = json!({ "toolName": "Bash", "input": { "command": "npm run dev" }, "background": true });
    let state = fold_of(vec![
        turn_1_row(
            "shell-start",
            "task.started",
            json!({
                "taskId": "shell-1", "agentKind": "background", "taskType": "local_bash", "title": "npm run dev", "toolUseId": "toolu_shell",
            }),
        ),
        row_with(
            "shell-item",
            "tool.started",
            json!({
                "itemType": "command_execution", "toolUseId": "bgshell:shell-1", "status": "inProgress", "title": "Background shell",
                "agentId": "shell-1", "data": data,
            }),
            json!({ "agentId": "shell-1", "turnId": "turn-1", "status": "inProgress" }),
        ),
        row_with(
            "shell-chunk",
            "tool.output",
            json!({ "toolUseId": "bgshell:shell-1", "streamKind": "command_output", "delta": "ready\n" }),
            json!({ "agentId": "shell-1" }),
        ),
    ]);

    let closings = closings_of(&state);
    assert_eq!(keys(&closings), ["call:bgshell:shell-1", "task:shell-1"]);
    let item = &closings[0].activity;
    assert_eq!(item.activity_kind, "tool.completed");
    assert_eq!(item.agent_id.as_deref(), Some("shell-1"), "the shell's own window, like its output");
    assert_eq!(item.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(
        without_presentation(item)["payload"],
        json!({
            "itemType": "command_execution",
            "toolUseId": "bgshell:shell-1",
            "status": "failed",
            "title": "Background shell",
            "data": data,
            "agentId": "shell-1",
        })
    );
    assert_eq!(closings[1].activity.activity_kind, "task.completed");
    let OpenWork { calls, tasks } = open_work_of(&applied(&state, &closings).activities);
    assert!(calls.is_empty() && tasks.is_empty());
}

/// stamps a task's closer with its start row's turn, so a rewind keeps or removes the two together
#[test]
fn stamps_a_closer_with_its_starts_turn() {
    // turn-1 launched the agent and settled; turn-2 was running when the host died.
    let mut events = in_turn_1(vec![
        turn_1_row("agent-start", "task.started", json!({ "taskId": "agent-1", "agentKind": "agent", "title": "Explorer" })),
        session_set("ready", None),
    ]);
    events.extend(turn("turn-2"));
    let state = fold_of(events);
    let closings = closings_of(&state);
    assert_eq!(closings[0].activity.turn_id.as_deref(), Some("turn-1"), "the start's turn, not the one running");

    let after = applied(&state, &closings);
    // A rewind that keeps the start keeps its stop: the agent does not read running again.
    assert_eq!(statuses(&rewound(&after, 1)), json!({ "agent-1": "interrupted" }));
    // One that removes the start removes the stop with it.
    assert_eq!(statuses(&rewound(&after, 0)), json!({}));
}

/// stamps a task whose start the window lost with its latest row's turn
#[test]
fn stamps_a_startless_task_with_its_latest_turn() {
    let state = fold_of(vec![row_with(
        "progress",
        "task.progress",
        json!({ "taskId": "agent-1", "agentKind": "agent", "title": "Explorer" }),
        json!({ "id": "task-progress:agent-1", "turnId": "turn-3" }),
    )]);
    assert_eq!(closings_of(&state)[0].activity.turn_id.as_deref(), Some("turn-3"));
}

fn approval(id: &str, request_id: &str, over: Value) -> DomainEvent {
    let payload = json!({
        "requestId": request_id, "requestKind": "command", "requestType": "command_execution_approval", "dismissible": false,
        "detail": "rm -rf build",
    });
    row_with(id, "approval.requested", payload, spread(json!({ "tone": "approval" }), &over))
}

/// cancels every parked request but a message-mode question, first, as the host's own settle does
#[test]
fn cancels_every_parked_request_first() {
    let questions = json!([{ "id": "q1", "header": "Pick", "question": "Which one?", "options": [{ "label": "A", "description": "a" }] }]);
    let state = fold_of(vec![
        // The turn a Stop would cancel them in: the one the head says is running.
        session_set("running", Some("turn-5")),
        row("t-start", "task.started", json!({ "taskId": "agent-1", "agentKind": "agent", "title": "Explorer" })),
        row_with(
            "c-start",
            "tool.started",
            json!({ "itemType": "command_execution", "toolUseId": "toolu_1", "title": "Bash" }),
            json!({ "agentId": "agent-1" }),
        ),
        // A background subagent's approval and question, raised between parent turns.
        approval("approval", "req-approval", json!({ "agentId": "agent-1" })),
        row_with(
            "question",
            "user-input.requested",
            json!({ "requestId": "req-question", "questions": questions, "dismissible": false }),
            json!({ "agentId": "agent-1", "turnId": "turn-1" }),
        ),
        // An async question may outlive its turn and still take a later message.
        row(
            "async",
            "user-input.requested",
            json!({ "requestId": "req-async", "questions": questions, "dismissible": true, "responseMode": "message" }),
        ),
        // Settled already: no closing.
        approval("done", "req-done", json!({})),
        row_with(
            "done-resolved",
            "approval.resolved",
            json!({ "requestId": "req-done", "requestType": "command_execution_approval", "decision": "accept" }),
            json!({ "tone": "approval" }),
        ),
    ]);
    let pending: Vec<&str> = state.pending.approvals.iter().map(|entry| entry.request_id.as_str()).collect();
    assert_eq!(pending, ["req-approval"]);

    let closings = closings_of(&state);
    // Settled before anything else, as a teardown settles them.
    assert_eq!(keys(&closings), ["request:req-approval", "request:req-question", "call:toolu_1", "task:agent-1"]);
    // The host's own cancellation (the Stop path's rows): nobody answered, so nothing says anyone did.
    let cancelled = |request_id: &str, activity_kind: &str, payload: Value| {
        json!({
            "kind": "activity", "id": format!("settle-cancel:{request_id}"), "tone": "info", "activityKind": activity_kind, "payload": payload,
            "turnId": "turn-5", "createdAt": NOW, "updatedAt": NOW,
        })
    };
    assert_eq!(
        without_presentation(&closings[0].activity),
        cancelled("req-approval", "approval.resolved", json!({ "requestId": "req-approval", "decision": "cancel" }))
    );
    assert_eq!(
        without_presentation(&closings[1].activity),
        cancelled("req-question", "user-input.resolved", json!({ "requestId": "req-question" }))
    );
    // The envelope's metadata names the request, as the host's own settle does.
    let request_ids: Vec<_> = closings.iter().map(|closing| closing.request_id.as_deref()).collect();
    assert_eq!(request_ids, [Some("req-approval"), Some("req-question"), None, None]);

    let after = applied(&state, &closings);
    assert!(after.pending.approvals.is_empty());
    let pending: Vec<&str> = after.pending.user_inputs.iter().map(|entry| entry.request_id.as_str()).collect();
    assert_eq!(pending, ["req-async"]);
}

/// cancels on the turn the caller names when it settled the turn first — the one the head said was running
#[test]
fn cancels_on_the_turn_the_caller_names() {
    let mut events = turn("turn-7");
    events.push(approval("approval", "req-1", json!({ "turnId": "turn-7" })));
    // The orphaned-thread reconcile settles the turn before it closes anything.
    events.push(session_set("error", None));
    let state = fold_of(events);
    let cancelled = |running_turn_id: Option<Option<&str>>| -> Vec<Option<String>> {
        let input = LeftoverWorkInput { running_turn_id, ..LeftoverWorkInput::new(NOW, &|| "unused".to_owned()) };
        leftover_work_closings(&state, input).into_iter().map(|closing| closing.activity.turn_id).collect()
    };
    assert_eq!(cancelled(Some(Some("turn-7"))), [Some("turn-7".to_owned())]);
    // Named nothing, the head decides: no turn is running any more.
    assert_eq!(cancelled(None), [None]);
}

/// skips what a caller already closed, and finds nothing in a thread with nothing open
#[test]
fn skips_what_was_already_closed() {
    let state = fold_of(vec![
        turn_1_row("p-start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": "toolu_1", "title": "Bash" })),
        row("t-start", "task.started", json!({ "taskId": "task-1", "agentKind": "agent", "title": "Explorer" })),
    ]);
    let closings = closings_of(&state);
    assert_eq!(keys(&closings), ["call:toolu_1", "task:task-1"]);
    let closed = IndexSet::from(["call:toolu_1".to_owned()]);
    let again = leftover_work_closings(&state, LeftoverWorkInput { closed: Some(&closed), ..LeftoverWorkInput::new(NOW, &counter("closing")) });
    assert_eq!(keys(&again), ["task:task-1"]);
    assert_eq!(closings_of(&applied(&state, &closings)), []);
    assert_eq!(closings_of(&fold_of(vec![user_said("user:1", "hello")])), []);
}

// legacyLaunchStarts — a launch id for an agent an older host launched with none

fn launches_of(state: &ThreadFoldState) -> Vec<ThreadActivityItem> {
    legacy_launch_starts(state, &counter("launch"))
}
/// `{ turnId, agentId, createdAt, updatedAt }`, stamped at `ms` after [`AT`].
fn stamped(turn_id: &str, agent_id: &str, ms: i64) -> Value {
    let at = date::iso(date::parse_ms(AT).unwrap() + ms);
    json!({ "turnId": turn_id, "agentId": agent_id, "createdAt": at, "updatedAt": at })
}
/// An OpenCode child as the normaliser wrote it before the relaunch fix: its run started at its own `session.created`, before the parent's `task`
/// part named it, so its start carries no launching call, and every later row carries the part's `callID` in its linkage.
fn legacy_open_code_child(child_id: &str) -> Vec<DomainEvent> {
    let call = format!("call_{child_id}");
    let linked = json!({
        "taskId": child_id, "title": "Explore the repo", "taskType": "subagent", "agentKind": "agent", "agentId": child_id, "role": "explore",
        "toolUseId": call,
    });
    let start = json!({ "taskId": child_id, "detail": "Subagent", "taskType": "subagent", "agentKind": "agent", "agentId": child_id });
    let done = spread(linked.clone(), &json!({ "status": "completed", "summary": "Found it" }));
    vec![
        row_with(&format!("start:{child_id}"), "task.started", start, stamped("turn-1", child_id, 1_000)),
        row_with(&format!("task-progress:{child_id}"), "task.progress", linked, stamped("turn-1", child_id, 2_000)),
        row_with(&format!("done:{child_id}"), "task.completed", done, stamped("turn-2", child_id, 5_000)),
    ]
}
/// `[taskId, toolUseId, turnId, agentId]` of each launch.
fn launch_facts(launches: &[ThreadActivityItem]) -> Vec<Value> {
    let of = |launch: &ThreadActivityItem| json!([launch.payload["taskId"], launch.payload["toolUseId"], launch.turn_id, launch.agent_id]);
    launches.iter().map(of).collect()
}

/// gives a settled legacy OpenCode agent one start that names a launch id, on its first start's turn and owner
#[test]
fn names_a_legacy_open_code_launch() {
    let state = fold_as("opencode", in_turn_1(legacy_open_code_child("ses_child")));
    let launches: Vec<Value> = launches_of(&state).iter().map(without_presentation).collect();
    let expected = json!({
        "kind": "activity",
        "id": "launch-1",
        "tone": "info",
        "activityKind": "task.started",
        "payload": {
            "taskId": "ses_child",
            // Its latest row's linkage (the roster's title does not move back) with the launch id it never had in place of the part's call.
            "agentKind": "agent",
            "taskType": "subagent",
            "agentId": "ses_child",
            "title": "Explore the repo",
            "role": "explore",
            "toolUseId": "legacy-launch:ses_child",
        },
        "turnId": "turn-1",
        "agentId": "ses_child",
        // The roster's own `updatedAt` for the agent: the cap ranking (live, idle, settled, newest first) does not move.
        "createdAt": "2026-09-24T10:00:05.000Z",
        "updatedAt": "2026-09-24T10:00:05.000Z",
    });
    assert_eq!(launches, [expected]);
}

/// gives a settled legacy Codex agent one too — a stopped one as much as a completed one
#[test]
fn names_a_legacy_codex_launch() {
    // `subAgentActivity started` before the fix: no `codex-launch:` id.
    let codex_child = |child_id: &str, end_kind: &str, status: &str| {
        let start = json!({
            "taskId": child_id, "detail": "reviewer", "agentKind": "agent", "taskType": "subagent", "agentId": child_id,
            "agentPath": format!("/root/{child_id}"), "title": "reviewer",
        });
        let end = json!({ "taskId": child_id, "status": status, "agentKind": "agent", "agentId": child_id });
        [
            row_with(&format!("start:{child_id}"), "task.started", start, json!({ "turnId": "turn-1", "agentId": child_id })),
            row_with(&format!("end:{child_id}"), end_kind, end, json!({ "agentId": child_id })),
        ]
    };
    let mut events = codex_child("thr-done", "task.completed", "completed").to_vec();
    events.extend(codex_child("thr-cut", "task.updated", "interrupted"));
    let state = fold_as("codex", in_turn_1(events));
    let expected = [
        json!(["thr-done", "legacy-launch:thr-done", "turn-1", "thr-done"]),
        json!(["thr-cut", "legacy-launch:thr-cut", "turn-1", "thr-cut"]),
    ];
    assert_eq!(launch_facts(&launches_of(&state)), expected);
}

/// gives none to an agent that needs none: launched with an id, idle, still active, a background task, or no start in the window
#[test]
fn names_no_launch_that_needs_none() {
    let ended = |id: &str, kind: &str, task_id: &str, status: &str, agent_kind: &str| {
        row(id, kind, json!({ "taskId": task_id, "status": status, "agentKind": agent_kind }))
    };
    let state = fold_as("codex", in_turn_1(vec![
        // A launch id already: the roster reopens it on a different one.
        turn_1_row("s-launched", "task.started", json!({ "taskId": "launched", "agentKind": "agent", "toolUseId": "codex-launch:item-1" })),
        ended("e-launched", "task.completed", "launched", "completed", "agent"),
        // Idle: any start reopens it, and one now would.
        turn_1_row("s-idle", "task.started", json!({ "taskId": "idle", "agentKind": "agent" })),
        ended("e-idle", "task.updated", "idle", "idle", "agent"),
        // Still running: the first load's closings settle it first.
        turn_1_row("s-running", "task.started", json!({ "taskId": "running", "agentKind": "agent" })),
        // A background task is no agent: it is never relaunched.
        turn_1_row("s-shell", "task.started", json!({ "taskId": "shell", "agentKind": "background", "taskType": "local_bash" })),
        ended("e-shell", "task.completed", "shell", "completed", "background"),
        // No start in the window: no launch row to stand for, no turn to ride.
        turn_1_row("p-startless", "task.progress", json!({ "taskId": "startless", "agentKind": "agent", "title": "Seen late" })),
        ended("e-startless", "task.completed", "startless", "completed", "agent"),
    ]));
    assert_eq!(launches_of(&state), []);
}

/// gives none on a Claude thread, whose agents always launched with an id
#[test]
fn names_no_launch_on_a_claude_thread() {
    let state = fold_as("claude", in_turn_1(legacy_open_code_child("task-1")));
    assert_eq!(launches_of(&state), []);
}

/// names a settled Grok agent the goals build started with none — a `subagent_spawned` no spawn call explained
#[test]
fn names_a_legacy_grok_launch() {
    // The 2026-09-24 goals build keyed such an agent by its subagent id and wrote no launch id: every goal-engine planner, worker, skeptic and
    // summarizer. After the merge replaces that host, a relaunch must reopen it.
    let start = json!({ "taskId": "g1", "taskType": "subagent", "agentKind": "agent", "agentId": "g1", "title": "goal plan writer" });
    let done = spread(start.clone(), &json!({ "status": "completed" }));
    let state = fold_as("grok", in_turn_1(vec![
        row_with("start:g1", "task.started", start, stamped("turn-1", "g1", 1_000)),
        row_with("done:g1", "task.completed", done, stamped("turn-1", "g1", 4_000)),
    ]));
    let launches = launches_of(&state);
    assert_eq!(launch_facts(&launches), [json!(["g1", "legacy-launch:g1", "turn-1", "g1"])]);
    assert_eq!(roster(&applied_rows(&state, &launches)), roster(&state), "it reads completed, exactly as before");
}

/// keeps the rows a capped roster lists: stamped with the roster's own `updatedAt`, never the load's time
#[test]
fn keeps_the_rows_a_capped_roster_lists() {
    // More settled agents than the roster lists: its cap keeps the newest `ROSTER_LIMIT` by `updatedAt`, ties in roster order.
    const COUNT: i64 = 105;
    let mut events = Vec::new();
    for i in 0..COUNT {
        let id = format!("ses_{i:03}");
        let start = json!({ "taskId": id, "taskType": "subagent", "agentKind": "agent", "agentId": id });
        let done = spread(start.clone(), &json!({ "status": "completed", "title": format!("Agent {i}") }));
        events.push(row_with(&format!("start:{id}"), "task.started", start, stamped("turn-1", &id, i * 10_000)));
        events.push(row_with(&format!("done:{id}"), "task.completed", done, stamped("turn-1", &id, i * 10_000 + 5_000)));
    }
    let state = fold_as("opencode", in_turn_1(events));
    let listed = |from: &ThreadFoldState| -> Vec<String> {
        fold_subagent_activities(&from.activities, RosterOptions::default()).iter().map(|agent| agent.id.clone()).collect()
    };
    let before = listed(&state);
    assert_eq!(before.len(), 100);
    assert!(!before.contains(&"ses_000".to_owned()), "the oldest settled agents are the ones past the cap");

    let mut launches = launches_of(&state);
    assert_eq!(launches.len() as i64, COUNT, "every one of them gets its launch named");
    assert_eq!(listed(&applied_rows(&state, &launches)), before, "the same rows, in the same order");
    // Stamped with the load's time, every legacy agent reads newest, all of them tied, and the cap keeps the oldest ones instead.
    for launch in &mut launches {
        (launch.created_at, launch.updated_at) = (NOW.to_owned(), NOW.to_owned());
    }
    assert_ne!(listed(&applied_rows(&state, &launches)), before);
}

/// gives each agent one, once: a second pass finds nothing
#[test]
fn names_each_launch_once() {
    let mut events = legacy_open_code_child("ses_a");
    events.extend(legacy_open_code_child("ses_b"));
    let state = fold_as("opencode", in_turn_1(events));
    let launches = launches_of(&state);
    let ids: Vec<&Value> = launches.iter().map(|launch| &launch.payload["toolUseId"]).collect();
    assert_eq!(ids, ["legacy-launch:ses_a", "legacy-launch:ses_b"]);
    assert_eq!(launches_of(&applied_rows(&state, &launches)), []);
}
