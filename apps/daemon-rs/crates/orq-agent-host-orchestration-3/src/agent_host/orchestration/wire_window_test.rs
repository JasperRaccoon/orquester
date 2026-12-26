//! Port of apps/daemon/src/agent-host/orchestration/wire-window.test.ts
use super::*;
use serde_json::{Value, json};

const AT: &str = "2026-10-24T00:00:00.000Z";

fn turn(n: usize, state: &str) -> Turn {
    json::from_value(json!({
        "turnId": format!("t-{n}"),
        "state": state,
        "turnCount": null,
        "requestedAt": AT,
        "startedAt": AT,
        "completedAt": if state == "completed" { Some(AT) } else { None },
        "assistantMessageId": null,
        "userMessageId": format!("user:t-{n}")
    }))
    .unwrap()
}

/// `base` with `extra`'s fields over its own.
fn item(mut base: Value, extra: Value) -> ThreadItem {
    json::spread(base.as_object_mut().unwrap(), &extra);
    json::from_value(base).unwrap()
}

fn prompt_with(n: usize, extra: Value) -> ThreadItem {
    // A prompt is written before its turn has an id: turnless, named by the turn.
    let base = json!({
        "kind": "message",
        "id": format!("user:t-{n}"),
        "role": "user",
        "text": format!("prompt {n}"),
        "turnId": null,
        "streaming": false,
        "createdAt": AT,
        "updatedAt": AT
    });
    item(base, extra)
}

fn prompt(n: usize) -> ThreadItem {
    prompt_with(n, json!({}))
}

fn reply(n: usize, extra: Value) -> ThreadItem {
    let base = json!({
        "kind": "message",
        "id": format!("reply:t-{n}"),
        "role": "assistant",
        "text": format!("reply {n}"),
        "turnId": format!("t-{n}"),
        "streaming": false,
        "createdAt": AT,
        "updatedAt": AT
    });
    item(base, extra)
}

fn row_with(id: &str, turn_id: Option<&str>, activity_kind: &str, payload: Value, extra: Value) -> ThreadItem {
    let base = json!({
        "kind": "activity",
        "id": id,
        "tone": "tool",
        "activityKind": activity_kind,
        "summary": id,
        "payload": payload,
        "turnId": turn_id,
        "createdAt": AT,
        "updatedAt": AT
    });
    item(base, extra)
}

fn row(id: &str, turn_id: &str, activity_kind: &str, payload: Value) -> ThreadItem {
    row_with(id, Some(turn_id), activity_kind, payload, json!({}))
}

struct Thread {
    turns: Vec<Turn>,
    items: Vec<ThreadItem>,
}

/// `count` settled turns, each a prompt, a call (started + completed) and a reply.
fn thread(count: usize) -> Thread {
    let (mut turns, mut items) = (Vec::new(), Vec::new());
    for n in 1..=count {
        let (turn_id, call) = (format!("t-{n}"), format!("call-{n}"));
        turns.push(turn(n, "completed"));
        items.extend([
            prompt(n),
            row(&format!("{call}:start"), &turn_id, "tool.started", json!({ "toolUseId": call })),
            row(&format!("{call}:done"), &turn_id, "tool.completed", json!({ "toolUseId": call })),
            reply(n, json!({})),
        ]);
    }
    Thread { turns, items }
}

fn every_row_below(candidates: &[ThreadItem]) -> Vec<bool> {
    vec![true; candidates.len()]
}

fn ids(items: &[ThreadItem]) -> Vec<&str> {
    items.iter().map(ThreadItem::id).collect()
}

/// `items` with `at..at` replaced by `extra`.
fn insert(items: &[ThreadItem], at: usize, extra: impl IntoIterator<Item = ThreadItem>) -> Vec<ThreadItem> {
    let mut items = items.to_vec();
    items.splice(at..at, extra);
    items
}

fn oldest_kept(thread: &Thread) -> Option<String> {
    wire_window_cut(&thread.turns, &thread.items).map(|cut| cut.oldest_kept.turn_id.to_owned())
}

/// "keeps the newest ten started turns, and nothing at all for a short thread"
#[test]
fn keeps_the_newest_ten_started_turns() {
    assert_eq!(oldest_kept(&thread(2)), None);
    assert_eq!(oldest_kept(&thread(10)), None);
    let long = thread(15);
    let cut = wire_window_cut(&long.turns, &long.items).unwrap();
    assert_eq!(cut.oldest_kept.turn_id, "t-6");
    assert_eq!(Vec::from_iter(cut.trimmable.iter().copied()), ["t-1", "t-2", "t-3", "t-4", "t-5"]);
    // A prompt belongs to the turn that names it; any other turnless row to none.
    assert_eq!(cut.turn_of(&prompt(3)), Some("t-3"));
    assert_eq!(cut.turn_of(&row_with("loose", None, "tool.completed", json!({}), json!({}))), None);
}

/// "keeps fewer turns once their rows pass the budget, but never fewer than two"
#[test]
fn keeps_fewer_turns_once_their_rows_pass_the_budget() {
    let mut long = thread(12);
    let detail = json!({ "detail": "x".repeat(512 * 1024) });
    // Turn 11 alone is past the budget: turns 11 and 12 are kept, the minimum.
    long.items.push(row("huge-11", "t-11", "tool.completed", detail.clone()));
    assert_eq!(oldest_kept(&long).as_deref(), Some("t-11"));
    // Turn 12 alone is past it: still two turns.
    long.items.push(row("huge-12", "t-12", "tool.completed", detail.clone()));
    assert_eq!(oldest_kept(&long).as_deref(), Some("t-11"));
    // A subagent's rows are never trimmed, so they do not count against it.
    let mut agents = thread(12);
    agents.items.push(row_with("agent-11", Some("t-11"), "tool.completed", detail, json!({ "agentId": "agent-a" })));
    assert_eq!(oldest_kept(&agents).as_deref(), Some("t-3"));
}

/// "never cuts past a turn that has not settled"
#[test]
fn never_cuts_past_a_turn_that_has_not_settled() {
    let mut long = thread(15);
    long.turns[3] = turn(4, "running");
    assert_eq!(oldest_kept(&long).as_deref(), Some("t-4"));
    long.turns[0] = turn(1, "running");
    assert_eq!(oldest_kept(&long), None);
}

/// `items` trimmed at the cut of the plain 15-turn thread they are built on.
fn trim(thread: &Thread, items: &[ThreadItem], place_below: impl FnOnce(&[ThreadItem]) -> Vec<bool>) -> Option<Vec<ThreadItem>> {
    trim_to_wire_window(items, &wire_window_cut(&thread.turns, &thread.items).unwrap(), place_below)
}

fn has(items: &[ThreadItem], item: &ThreadItem) -> bool {
    items.iter().any(|other| row_id(other) == row_id(item))
}

fn has_id(items: &[ThreadItem], id: &str) -> bool {
    items.iter().any(|item| item.id() == id)
}

/// "drops the settled older turns' rows, prompts included, and keeps the newest turns whole"
#[test]
fn drops_the_settled_older_turns_rows() {
    let t = thread(15);
    let kept = trim(&t, &t.items, every_row_below).unwrap();
    assert_eq!(ids(&kept), ids(&t.items[5 * 4..]), "turns 6..15 whole, turns 1..5 gone");
}

/// "keeps a row the caller does not place below the cut, and answers null when nothing goes"
#[test]
fn keeps_a_row_the_caller_does_not_place_below_the_cut() {
    let t = thread(15);
    let kept = trim(&t, &t.items, |candidates| candidates.iter().map(|item| item.id() != "reply:t-2").collect()).unwrap();
    assert!(has_id(&kept, "reply:t-2"));
    assert_eq!(trim(&t, &t.items, |_| Vec::new()), None);
}

/// "never drops a subagent's row, a task or roster row, an open request, a compaction, a goal row or open work"
#[test]
fn never_drops_a_protected_row() {
    let t = thread(15);
    let protected_rows = [
        row_with("agent-row", Some("t-1"), "tool.completed", json!({ "toolUseId": "agent-call" }), json!({ "agentId": "agent-a" })),
        // Unstamped, but its call is the agent's: the agent's drill-in shows it.
        row("agent-chunk", "t-1", "tool.output", json!({ "toolUseId": "agent-call" })),
        reply(1, json!({ "id": "agent-reasoning", "role": "reasoning", "agentId": "agent-a" })),
        row("launch", "t-1", "task.started", json!({ "taskId": "agent-a", "agentKind": "agent" })),
        row("progress", "t-2", "tool.progress", json!({ "taskId": "shell-1" })),
        row("open-question", "t-2", "user-input.requested", json!({ "requestId": "q-1" })),
        row("compacted", "t-3", "context-compaction", json!({ "state": "compacted" })),
        row("goal", "t-3", "goal.updated", json!({})),
        row("running-call", "t-4", "tool.started", json!({ "toolUseId": "still-running" })),
    ];
    let items = insert(&t.items, t.items.len(), protected_rows.iter().cloned());
    let kept = trim(&t, &items, every_row_below).unwrap();
    for item in &protected_rows {
        assert!(has(&kept, item), "{} is kept", item.id());
    }
    assert!(!has_id(&kept, "reply:t-1"));
}

/// "keeps the newest parent row of each kind and the newest parent message of each role"
#[test]
fn keeps_the_newest_parent_row_of_each_kind_and_role() {
    let t = thread(15);
    let plan = row("plan", "t-2", "turn.plan.updated", json!({ "plan": [] }));
    let thinking = reply(3, json!({ "id": "thinking-3", "role": "reasoning" }));
    let older_plan = row("older-plan", "t-1", "turn.plan.updated", json!({ "plan": [] }));
    let items = insert(&insert(&t.items, 8, [plan.clone(), thinking.clone()]), 4, [older_plan.clone()]);
    let kept = trim(&t, &items, every_row_below).unwrap();
    assert!(has(&kept, &plan), "the plan checklist still has its plan");
    assert!(has(&kept, &thinking));
    assert!(!has(&kept, &older_plan));
}

/// "never keeps a lone request row as the newest of its kind: a resolved request goes as a pair"
#[test]
fn a_resolved_request_goes_as_a_pair() {
    let t = thread(15);
    // The thread's only approval, resolved in an old turn: kept alone, its `*.requested` row would re-derive as pending on the client.
    let asked = row("asked", "t-2", "approval.requested", json!({ "requestId": "a-1" }));
    let answered = row("answered", "t-2", "approval.resolved", json!({ "requestId": "a-1" }));
    let kept = trim(&t, &insert(&t.items, 8, [asked.clone(), answered.clone()]), every_row_below).unwrap();
    assert!(!has(&kept, &asked) && !has(&kept, &answered));
}

/// "keeps the newest plan proposal only while nothing implemented it, with the deltas that hold its text"
#[test]
fn keeps_the_newest_plan_proposal_only_while_nothing_implemented_it() {
    let t = thread(15);
    let plan = row("plan-2", "t-2", "turn.proposed.completed", json!({}));
    let deltas = [
        row("delta-a", "t-2", "turn.proposed.delta", json!({ "delta": "# Plan\n" })),
        row("delta-b", "t-2", "turn.proposed.delta", json!({ "delta": "step one" })),
    ];
    let with_plan = insert(&t.items, 8, deltas.iter().cloned().chain([plan.clone()]));
    let open = trim(&t, &with_plan, every_row_below).unwrap();
    assert!(has(&open, &plan), "not implemented: the composer still offers it");
    assert!(deltas.iter().all(|delta| has(&open, delta)), "its text streamed: its deltas stay with it");
    // The next turn's prompt implemented it: kept, the plan would read as not implemented.
    let implementing =
        prompt_with(3, json!({ "text": "PLEASE IMPLEMENT THIS PLAN:\n# Plan\nstep one", "createdAt": "2026-10-24T00:00:01.000Z" }));
    let implemented: Vec<ThreadItem> =
        with_plan.iter().map(|item| if item.id() == "user:t-3" { implementing.clone() } else { item.clone() }).collect();
    let gone = trim(&t, &implemented, every_row_below).unwrap();
    assert!(!has(&gone, &plan) && !has(&gone, &implementing));
    assert!(!deltas.iter().any(|delta| has(&gone, delta)));
}

/// "drops a call whole or keeps it whole"
#[test]
fn drops_a_call_whole_or_keeps_it_whole() {
    let t = thread(15);
    // Call 2's close is written in a kept turn's place: the whole call stays.
    let late_close = row("call-2:late", "t-14", "tool.completed", json!({ "toolUseId": "call-2" }));
    let kept = trim(&t, &insert(&t.items, t.items.len(), [late_close]), every_row_below).unwrap();
    assert!(["call-2:start", "call-2:done", "call-2:late"].iter().all(|id| has_id(&kept, id)));
    assert!(!has_id(&kept, "call-3:start"));
}
