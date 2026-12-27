//! Port of apps/daemon/src/agent-host/adapters/codex/child-items.test.ts
//!
//! A collab child's own calls are its rows: items, output and all (plan `2026-09-24-follow-ups-adapters-output-composer-history`, Task 3).
//!
//! A child's items become item events owned by the child (its thread id on the envelope AND the payload) under ids namespaced by the child's
//! thread, because a child's `call_1` must never be the parent's `call_1`. Every row of one call rides the PARENT turn that was live when the
//! call started; the child's own provider turn stays in `providerRefs`.
//!
//! No capture spawns a child (fixtures README observation 20), so these drive the normaliser with frames of the protocol's shapes, and the
//! last tests run them through ingestion and the real fold.
use super::super::fold_testing::{fold_codex_log, ingest_codex_drafts};
use super::super::test_support::{CHILD, CHILD_PATH, PARENT, command_item, item_id_of, notify, parent_normaliser, payload, turn, type_of};
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeSubagent;

const PARENT_TURN: &str = "parent-turn";
const CHILD_TURN: &str = "child-turn";
/// The same raw id in BOTH threads: the collision the child's namespace prevents.
const CALL: &str = "call_1";

fn turn_started(n: &CodexNormaliser, thread_id: &str, turn_id: &str) -> Vec<RuntimeEventDraft> {
    notify(n, "turn/started", &json!({ "threadId": thread_id, "turn": turn(turn_id, "inProgress") }))
}

fn turn_completed(n: &CodexNormaliser, thread_id: &str, turn_id: &str, status: &str) -> Vec<RuntimeEventDraft> {
    notify(n, "turn/completed", &json!({ "threadId": thread_id, "turn": turn(turn_id, status) }))
}

fn item_started(n: &CodexNormaliser, thread_id: &str, turn_id: &str, item: Value) -> Vec<RuntimeEventDraft> {
    notify(n, "item/started", &json!({ "item": item, "threadId": thread_id, "turnId": turn_id, "startedAtMs": 0 }))
}

fn item_completed(n: &CodexNormaliser, thread_id: &str, turn_id: &str, item: Value) -> Vec<RuntimeEventDraft> {
    notify(n, "item/completed", &json!({ "item": item, "threadId": thread_id, "turnId": turn_id, "completedAtMs": 1 }))
}

fn output_delta(n: &CodexNormaliser, thread_id: &str, turn_id: &str, item_id: &str, delta: &str) -> Vec<RuntimeEventDraft> {
    let params = json!({ "threadId": thread_id, "turnId": turn_id, "itemId": item_id, "delta": delta });
    notify(n, "item/commandExecution/outputDelta", &params)
}

fn running(id: &str) -> Value {
    command_item(id, "inProgress", None)
}

fn activity(id: &str, kind: &str, agent_thread_id: &str, agent_path: &str) -> Value {
    json!({ "type": "subAgentActivity", "id": id, "kind": kind, "agentThreadId": agent_thread_id, "agentPath": agent_path })
}

/// The parent's launch record for the child, then the child's own first turn.
fn launch_child(n: &CodexNormaliser) -> Vec<RuntimeEventDraft> {
    let mut drafts = item_completed(n, PARENT, PARENT_TURN, activity("sub-launch", "started", CHILD, CHILD_PATH));
    drafts.extend(turn_started(n, CHILD, CHILD_TURN));
    drafts
}

/// A normaliser whose parent turn runs and whose child was launched.
fn launched() -> CodexNormaliser {
    let n = parent_normaliser();
    turn_started(&n, PARENT, PARENT_TURN);
    launch_child(&n);
    n
}

/// Every draft that is not the roster's progress tick, as `[type, itemId, agentId, turnId]`.
fn call_rows(drafts: &[RuntimeEventDraft]) -> Value {
    let calls = drafts.iter().filter(|draft| type_of(draft) != "task.progress");
    calls.map(|draft| json!([type_of(draft), draft.item_id, draft.agent_id, draft.turn_id])).collect()
}

fn refs(turn_id: &str, item_id: &str) -> Option<ProviderRefs> {
    Some(item_refs(Some(turn_id), Some(item_id)))
}

// A collab child's calls are its own rows (Task 3)

/// "a child's command is item.started, its output chunks and item.completed — owned by the child, under a namespaced id"
#[test]
fn a_childs_command_is_its_own() {
    let n = launched();
    let started = item_started(&n, CHILD, CHILD_TURN, running(CALL));
    let child_call = item_id_of(&started, "item.started");
    assert_ne!(child_call, CALL, "the child cannot collide with the parent's raw item id");
    let chunks = [output_delta(&n, CHILD, CHILD_TURN, CALL, "ok 1\n"), output_delta(&n, CHILD, CHILD_TURN, CALL, "ok 2\n")].concat();
    let completed = item_completed(&n, CHILD, CHILD_TURN, command_item(CALL, "completed", Some("ok 1\nok 2\n")));

    let all = [started.clone(), chunks.clone(), completed.clone()].concat();
    assert_eq!(
        call_rows(&all),
        json!([
            ["item.started", child_call, CHILD, PARENT_TURN],
            ["content.delta", child_call, CHILD, PARENT_TURN],
            ["content.delta", child_call, CHILD, PARENT_TURN],
            ["item.completed", child_call, CHILD, PARENT_TURN],
        ])
    );
    for draft in [started, completed].concat().iter().filter(|draft| type_of(draft).starts_with("item.")) {
        assert_eq!(payload(draft)["agentId"], CHILD, "{}: the owner rides the payload too", type_of(draft));
        assert_eq!(payload(draft)["itemType"], "command_execution");
    }
    for (draft, delta) in chunks.iter().zip(["ok 1\n", "ok 2\n"]) {
        assert_eq!(payload(draft), json!({ "streamKind": "command_output", "delta": delta }));
    }
    // The provider's own ids stay beside ours, for correlating a capture.
    for draft in all.iter().filter(|draft| type_of(draft) != "task.progress") {
        assert_eq!(draft.provider_refs, refs(CHILD_TURN, CALL));
    }
}

/// "the parent's own item under the same raw id stays the parent's: its id, no owner"
#[test]
fn the_parents_item_stays_the_parents() {
    let n = launched();
    let child_call = item_id_of(&item_started(&n, CHILD, CHILD_TURN, running(CALL)), "item.started");
    assert_ne!(child_call, CALL);

    let own = [
        item_started(&n, PARENT, PARENT_TURN, running(CALL)),
        output_delta(&n, PARENT, PARENT_TURN, CALL, "mine\n"),
        item_completed(&n, PARENT, PARENT_TURN, command_item(CALL, "completed", Some("mine\n"))),
    ]
    .concat();
    assert_eq!(
        call_rows(&own),
        json!([
            ["item.started", CALL, null, PARENT_TURN],
            ["content.delta", CALL, null, PARENT_TURN],
            ["item.completed", CALL, null, PARENT_TURN],
        ])
    );
    for draft in own.iter().filter(|draft| type_of(draft).starts_with("item.")) {
        assert!(payload(draft).get("agentId").is_none());
    }
    // The parent's completion closed the parent's call, never the child's.
    let mut child_end = turn_completed(&n, CHILD, CHILD_TURN, "completed");
    child_end.retain(|draft| type_of(draft) == "item.completed");
    let closed: Vec<_> = child_end.into_iter().map(|draft| draft.item_id).collect();
    assert_eq!(closed, [Some(child_call)]);
}

/// "every row of a call rides the parent turn it started in; a call started between parent turns has none"
#[test]
fn a_call_rides_the_turn_it_started_in() {
    let n = launched();
    let first_id = item_id_of(&item_started(&n, CHILD, CHILD_TURN, running("call_a")), "item.started");

    // The parent's turn settles while the child works on (§3.1: background work outlives the turn): it closes the parent's calls, not the
    // child's.
    let settled = turn_completed(&n, PARENT, PARENT_TURN, "completed");
    assert!(!settled.iter().any(|draft| draft.item_id.as_ref() == Some(&first_id)), "a child's call is the child's to end");

    let late = [
        output_delta(&n, CHILD, CHILD_TURN, "call_a", "late\n"),
        item_started(&n, CHILD, CHILD_TURN, running("call_b")),
        item_completed(&n, CHILD, CHILD_TURN, command_item("call_a", "completed", Some("late\n"))),
        item_completed(&n, CHILD, CHILD_TURN, command_item("call_b", "completed", Some("b\n"))),
    ]
    .concat();
    let second_id = item_id_of(&late, "item.started");
    assert_ne!(second_id, first_id);
    assert_eq!(
        call_rows(&late),
        json!([
            ["content.delta", first_id, CHILD, PARENT_TURN],
            ["item.started", second_id, CHILD, null],
            ["item.completed", first_id, CHILD, PARENT_TURN],
            ["item.completed", second_id, CHILD, null],
        ])
    );
}

/// "the child's own turn/completed closes the calls it abandoned, before its task row; thread/closed closes the rest"
#[test]
fn the_childs_end_closes_its_calls() {
    let n = launched();
    let first_id = item_id_of(&item_started(&n, CHILD, CHILD_TURN, running("call_a")), "item.started");

    // `turn/interrupt` abandons an in-progress item with no `item/completed` of its own (fixtures README observation 5): a child's as well.
    let interrupted = turn_completed(&n, CHILD, CHILD_TURN, "interrupted");
    assert_eq!(call_rows(&interrupted), json!([["item.completed", first_id, CHILD, PARENT_TURN], ["task.updated", null, CHILD, null]]));
    assert_eq!(payload(&interrupted[0]), json!({ "itemType": "command_execution", "status": "failed", "agentId": CHILD }));

    turn_started(&n, CHILD, "child-turn-2");
    let second_id = item_id_of(&item_started(&n, CHILD, "child-turn-2", running("call_b")), "item.started");
    let closed = notify(&n, "thread/closed", &json!({ "threadId": CHILD }));
    let rows: Value = closed.iter().map(|draft| json!([type_of(draft), draft.item_id, draft.agent_id])).collect();
    assert_eq!(rows, json!([["item.completed", second_id, CHILD], ["task.completed", null, CHILD]]));
    assert_eq!(payload(&closed[0])["status"], "failed");
}

/// "a child's turn that COMPLETED closes a call it left open as completed, as the parent's rule does"
#[test]
fn a_completed_child_turn_closes_as_completed() {
    let n = launched();
    let first_id = item_id_of(&item_started(&n, CHILD, CHILD_TURN, running("call_a")), "item.started");
    let settled = turn_completed(&n, CHILD, CHILD_TURN, "completed");
    let rows: Value = settled.iter().map(|draft| json!([type_of(draft), draft.item_id, draft.agent_id])).collect();
    assert_eq!(rows, json!([["item.completed", first_id, CHILD], ["task.updated", null, CHILD]]));
    assert_eq!(payload(&settled[0])["status"], "completed");
    assert_eq!(payload(&settled[1])["status"], "idle");
}

/// "a child's MCP progress is the child's: its namespaced call, its task, the call's turn"
#[test]
fn a_childs_mcp_progress_is_its_own() {
    let n = launched();
    let call = json!({
        "type": "mcpToolCall", "id": "call_m", "server": "serena", "tool": "search", "status": "inProgress", "arguments": {},
        "appContext": null, "pluginId": null, "readOnlyHint": true, "result": null, "error": null, "durationMs": null,
    });
    let id = item_id_of(&item_started(&n, CHILD, CHILD_TURN, call), "item.started");
    let params = json!({ "threadId": CHILD, "turnId": CHILD_TURN, "itemId": "call_m", "message": "indexing 3/9" });
    let progress = notify(&n, "item/mcpToolCall/progress", &params);
    assert_eq!(call_rows(&progress), json!([["tool.progress", id, CHILD, PARENT_TURN]]));
    assert_eq!(
        payload(&progress[0]),
        json!({ "toolUseId": id, "toolName": "serena: search", "summary": "indexing 3/9", "taskId": CHILD })
    );
    assert_eq!(progress[0].provider_refs, refs(CHILD_TURN, "call_m"));
}

/// "a child's file change: its patch updates and its output are the child's too"
#[test]
fn a_childs_file_change_is_its_own() {
    let n = launched();
    let changes = json!([{ "path": "/w/p/a.ts", "kind": { "type": "add" }, "diff": "+a\n" }]);
    let item = json!({ "type": "fileChange", "id": "call_f", "changes": changes, "status": "inProgress" });
    let started = item_started(&n, CHILD, CHILD_TURN, item);
    let patched = json!({ "threadId": CHILD, "turnId": CHILD_TURN, "itemId": "call_f", "changes": changes });
    let update = notify(&n, "item/fileChange/patchUpdated", &patched);
    let output = json!({
        "threadId": CHILD, "turnId": CHILD_TURN, "itemId": "call_f", "delta": "Success. Updated the following files:\nA a.ts\n",
    });
    let chunk = notify(&n, "item/fileChange/outputDelta", &output);

    let id = item_id_of(&started, "item.started");
    assert_eq!(
        call_rows(&[started, update.clone(), chunk.clone()].concat()),
        json!([
            ["item.started", id, CHILD, PARENT_TURN],
            ["item.updated", id, CHILD, PARENT_TURN],
            ["content.delta", id, CHILD, PARENT_TURN],
        ])
    );
    assert_eq!(payload(&update[0])["itemType"], "file_change");
    assert_eq!(payload(&update[0])["agentId"], CHILD);
    assert_eq!(payload(&chunk[0])["streamKind"], "file_change_output");
}

fn agent_message(id: &str, text: &str) -> Value {
    json!({
        "type": "agentMessage", "id": id, "text": text, "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null,
    })
}

/// "a child's message and reasoning items are neither item rows nor roster ticks"
#[test]
fn a_childs_messages_are_no_rows() {
    // Only a call is a row: the child's own text streams are still dropped (its deltas are chatter), so its message items would be empty rows.
    // Nor are they ticks: a tick is the agent's one progress row, and one that names no call would blank its last tool.
    let n = launched();
    let reasoning = json!({ "type": "reasoning", "id": "rs_1", "summary": [], "content": [] });
    assert_eq!(item_started(&n, CHILD, CHILD_TURN, reasoning), []);
    assert_eq!(item_completed(&n, CHILD, CHILD_TURN, agent_message("msg_1", "done")), []);
}

// A child's call through ingestion and the fold (Task 3)

/// The roster the steps fold to.
async fn roster(steps: &[Vec<RuntimeEventDraft>]) -> Rc<Vec<Rc<RuntimeSubagent>>> {
    fold_codex_log(&ingest_codex_drafts(steps).await.expect("ingestion")).roster
}

/// An agent's roster row, as JSON.
fn agent(roster: &[Rc<RuntimeSubagent>], id: &str) -> Value {
    json!(roster.iter().find(|row| row.id == id).unwrap_or_else(|| panic!("no agent {id}")))
}

/// "a child's roster row keeps its launch's name through every tick, and carries its own usage"
#[rt::test(paused)]
async fn a_childs_roster_row_keeps_its_name() {
    // Every tick used to put what the child was doing in `description`, which ingestion makes the row's title: the roster read "agent <thread
    // id>", "unknown" or the command line instead of the agent's name, and the child's own token usage was dropped (the Codex fleet of
    // 2026-09-28).
    let n = parent_normaliser();
    let usage = json!({
        "threadId": CHILD, "turnId": CHILD_TURN,
        "tokenUsage": {
            "total": {
                "totalTokens": 29685, "inputTokens": 29620, "cachedInputTokens": 14592, "cacheWriteInputTokens": 0, "outputTokens": 65,
                "reasoningOutputTokens": 0,
            },
            "last": {
                "totalTokens": 14877, "inputTokens": 14847, "cachedInputTokens": 14592, "cacheWriteInputTokens": 0, "outputTokens": 30,
                "reasoningOutputTokens": 0,
            },
            "modelContextWindow": 258400,
        },
    });
    let steps = [
        turn_started(&n, PARENT, PARENT_TURN),
        launch_child(&n),
        item_started(&n, CHILD, CHILD_TURN, running("call_1")),
        item_completed(&n, CHILD, CHILD_TURN, command_item("call_1", "completed", Some("ok\n"))),
        notify(&n, "thread/tokenUsage/updated", &usage),
    ];
    let agent = agent(&roster(&steps).await, CHILD);
    assert_eq!(agent["title"], "explorer");
    assert_eq!(agent["lastToolName"], "Shell");
    assert_eq!(
        agent["usage"],
        json!({
            "totalTokens": 29685, "inputTokens": 29620, "cachedInputTokens": 14592, "outputTokens": 65, "reasoningOutputTokens": 0,
            "toolUses": 1,
        })
    );
    assert_eq!(agent["status"], "running");
}

/// "a child's own launch record starts its agent, owned by the child"
#[rt::test(paused)]
async fn a_childs_launch_record_starts_its_agent() {
    // A child spawning an agent of its own reports the launch on ITS thread; it used to be only an "unknown" tick of the child, and the
    // grandchild had no start and no name.
    let n = parent_normaliser();
    let grandchild = activity("call_spawn", "started", "grandchild-thread", &format!("{CHILD_PATH}/timeline"));
    let steps = [
        turn_started(&n, PARENT, PARENT_TURN),
        launch_child(&n),
        item_completed(&n, CHILD, CHILD_TURN, grandchild),
        turn_started(&n, "grandchild-thread", "grandchild-turn"),
    ];
    let roster = roster(&steps).await;
    let row = agent(&roster, "grandchild-thread");
    assert_eq!(row["title"], "timeline");
    assert_eq!(row["parentAgentId"], CHILD);
    assert_eq!(row["status"], "running");
    assert_eq!(agent(&roster, CHILD)["title"], "explorer");
}

/// "paired child end records around its turn completion produce one end with its answer as the result"
#[rt::test(paused)]
async fn paired_end_records_make_one_end() {
    // Observed on 0.155.1 (fixtures README observation 24): the end record comes twice, as item/started and item/completed, with the child's
    // own turn/completed between the two. That wrote two ends and an `idle` between them, so the row read completed → idle → completed, and
    // the child's answer (its last message) was dropped.
    for (kind, result) in [("completed", json!("3 files, all clean.")), ("interrupted", json!(null))] {
        let end_record = || activity(&format!("subagent-completed-{CHILD_TURN}"), kind, CHILD, CHILD_PATH);
        let n = parent_normaliser();
        let steps = [
            turn_started(&n, PARENT, PARENT_TURN),
            launch_child(&n),
            item_completed(&n, CHILD, CHILD_TURN, agent_message("msg_answer", "3 files, all clean.")),
            item_started(&n, PARENT, PARENT_TURN, end_record()),
            turn_completed(&n, CHILD, CHILD_TURN, kind),
            item_completed(&n, PARENT, PARENT_TURN, end_record()),
        ];
        let ends = steps.iter().flatten().filter(|draft| matches!(type_of(draft).as_str(), "task.completed" | "task.updated")).count();
        assert_eq!(ends, 1, "{kind}: one end, no idle and no second copy");
        let agent = agent(&roster(&steps).await, CHILD);
        assert_eq!(agent["status"], kind);
        assert_eq!(agent["result"], result);
    }
}
