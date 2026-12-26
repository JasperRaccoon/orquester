//! Port of packages/api/src/agent-chat/fold.retention.test.ts
//!
//! Retention boundaries and exceptions from the fold-performance and long-call contracts. Here and not beside `fold.rs`: the last
//! round trip needs this crate's snapshot.
//!
//! The retention numbers below come from the approved fold-performance design B and its running-work follow-up; keep them independent
//! of the production constants.
use super::fold_snapshot::{deserialize_fold_state, serialize_fold_state};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ThreadActivityItem, ThreadActivityTone, ThreadItem, ThreadMessageRole, ThreadSessionStatus,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{DomainEvent, ThreadRevertedPayload};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{
    FoldEvictions, ThreadFoldState, apply_domain_event, create_empty_thread_state, fold_thread, items_dropped_by_retention,
};
use orq_api_agent_chat_9::api_pkg::agent_chat::test_helpers::{
    activity, activity_at, activity_with_id, agent_task, appended, created, ev, reset, sent, session_set, turn_start,
};
use serde_json::{Value, json};
use std::rc::Rc;

const AGENTS: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];

/// `activity(kind, payload, { id, agentId })`.
fn owned(kind: &str, payload: Value, id: &str, agent_id: Option<&str>) -> ThreadActivityItem {
    ThreadActivityItem { agent_id: agent_id.map(str::to_owned), ..activity_with_id(kind, payload, id) }
}

fn parent_row(index: usize) -> DomainEvent {
    appended(activity_with_id("tool.completed", json!({ "toolUseId": format!("p{index}") }), &format!("p-{index}")))
}

fn agent_row_at(agent_id: &str, index: usize, created_at: Option<&str>) -> DomainEvent {
    appended(ThreadActivityItem {
        id: format!("{agent_id}-row-{index}"),
        agent_id: Some(agent_id.into()),
        ..activity_at("tool.completed", json!({ "toolUseId": format!("{agent_id}-{index}") }), created_at)
    })
}

fn agent_row(agent_id: &str, index: usize) -> DomainEvent {
    agent_row_at(agent_id, index, None)
}

fn message(index: usize) -> DomainEvent {
    sent(&format!("m-{index}"), ThreadMessageRole::Assistant, &format!("m{index}"), false, None)
}

/// Folds `events`, returning the state after each one.
fn states_of(events: &[DomainEvent]) -> Vec<ThreadFoldState> {
    let step = |state: &mut ThreadFoldState, event: &DomainEvent| {
        *state = apply_domain_event(state.clone(), event);
        Some(state.clone())
    };
    events.iter().scan(create_empty_thread_state(), step).collect()
}

fn dropped_ids(state: &ThreadFoldState) -> Vec<&str> {
    items_dropped_by_retention(state).iter().map(ThreadItem::id).collect()
}

fn trims(state: &ThreadFoldState) -> bool {
    !items_dropped_by_retention(state).is_empty()
}

/// The activities `agent_id` owns; the parent's for `None`.
fn rows_of<'a>(state: &'a ThreadFoldState, agent_id: Option<&str>) -> Vec<&'a ThreadActivityItem> {
    state.activities.iter().map(Rc::as_ref).filter(|row| row.agent_id.as_deref() == agent_id).collect()
}

fn agent_rows(state: &ThreadFoldState) -> usize {
    state.activities.iter().filter(|row| row.agent_id.is_some()).count()
}

fn holds(state: &ThreadFoldState, id: &str) -> bool {
    state.activities.iter().any(|row| row.id == id)
}

fn ids(prefix: &str, range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|index| format!("{prefix}{index}")).collect()
}

const fn evicted(activities: bool, messages: bool) -> Option<FoldEvictions> {
    Some(FoldEvictions { activities, messages })
}

/// the parent window grows to its limit plus slack, then one trim cuts it to the limit
#[test]
fn the_parent_window_grows_to_its_limit_plus_slack_then_one_trim_cuts_it_to_the_limit() {
    reset();
    let mut events = vec![created()];
    events.extend((0..=500 + 50).map(parent_row));
    let states = states_of(&events);
    let (trimmed, before) = states.split_last().unwrap();
    let before_trim = before.last().unwrap();
    assert_eq!(before_trim.activities.len(), 500 + 50);
    assert!(!before.iter().any(trims), "no step before the trigger drops anything");
    assert_eq!(before_trim.evicted, None, "nothing was ever evicted yet");

    assert_eq!(trimmed.activities.len(), 500);
    assert_eq!(dropped_ids(trimmed), ids("p-", 0..50 + 1), "the oldest rows, in list order");
    assert_eq!(trimmed.activities[0].id, format!("p-{}", 50 + 1));
    assert_eq!(trimmed.evicted, evicted(true, false));
}

/// an agent's own window trims past 200 + 50 of its rows, keeping its anchors
#[test]
fn an_agent_s_own_window_trims_past_200_50_of_its_rows_keeping_its_anchors() {
    reset();
    let mut events = vec![
        created(),
        appended(activity_with_id("task.started", agent_task("ag", json!({})), "anchor-start")),
        // An anchor the agent owns itself (a nested agent's launch row) is exempt in the agent's window too.
        appended(owned("task.started", agent_task("nested", json!({})), "anchor-nested", Some("ag"))),
    ];
    // Past the gate first, with parent rows that stay under their own trigger.
    events.extend((0..300).map(parent_row));
    events.extend((0..=200 + 50).map(|index| agent_row("ag", index)));
    let states = states_of(&events);
    let (trimmed, before) = states.split_last().unwrap();
    assert_eq!(rows_of(before.last().unwrap(), Some("ag")).len(), 200 + 50 + 1);
    let kept = rows_of(trimmed, Some("ag"));
    assert_eq!(kept.len(), 200 + 1, "cut to its last 200 rows, plus its own anchor");
    assert_eq!(kept[0].id, "anchor-nested");
    assert_eq!(kept[1].id, format!("ag-row-{}", 50 + 1));
    assert!(holds(trimmed, "anchor-start"));
    assert_eq!(rows_of(trimmed, None).len(), 301, "the parent rows are untouched: their class never passed its trigger");
}

/// the gate: 400 activities of one agent fold losslessly — a history page never trims
#[test]
fn the_gate_400_activities_of_one_agent_fold_losslessly_a_history_page_never_trims() {
    reset();
    // A history page folds up to 400 activities (`HISTORY_PAGE_ACTIVITIES`) and must be lossless. One agent's 400 rows are far past that
    // agent's own trigger, but nothing may trim while the list holds at most 500 rows.
    let mut events = vec![created(), appended(activity_with_id("task.started", agent_task("solo", json!({})), "anchor"))];
    events.extend((0..400).map(|index| agent_row("solo", index)));
    events.extend((0..99).map(parent_row));
    let states = states_of(&events);
    assert!(!states.iter().any(trims));
    let last = states.last().unwrap();
    assert_eq!(last.activities.len(), 500, "400 + 99 + the anchor, all kept");
    assert_eq!(last.evicted, None);

    // One row more opens the gate, and the agent's window trims at once.
    let opened = apply_domain_event(last.clone(), &parent_row(99));
    assert_eq!(rows_of(&opened, Some("solo")).len(), 200);
    assert_eq!(items_dropped_by_retention(&opened).len(), 400 - 200);
}

/// the ceiling across agents trims past 2 000 + 200 of their rows, oldest first, ties in list order
#[test]
fn the_ceiling_across_agents_trims_past_2_000_200_of_their_rows_oldest_first_ties_in_list_order() {
    reset();
    let mut events = vec![created()];
    events.extend(AGENTS.map(|id| appended(activity_with_id("task.started", agent_task(id, json!({})), &format!("start-{id}")))));
    // Round robin, every agent's row of one round stamped with the same instant: the ceiling sorts by `createdAt`, and a tie must keep
    // the list's order.
    let mut round = 0;
    while events.len() < 1 + AGENTS.len() + 2_000 + 200 + 1 {
        let stamp = rt::date::iso(rt::date::utc(2026, 5, 1, 0, 0, 0, 0) + round as i64 * 1000);
        events.extend(AGENTS.map(|id| agent_row_at(id, round, Some(&stamp))));
        round += 1;
    }
    let states = states_of(&events);
    let trim_step = states.iter().position(trims).expect("a trim");
    let trimmed = &states[trim_step];
    assert_eq!(agent_rows(&states[trim_step - 1]), 2_000 + 200);
    assert_eq!(agent_rows(trimmed), 2_000, "cut to exactly the ceiling");
    // The dropped rows are the oldest rounds, and within the last round cut the agents in list order.
    let mut dropped = dropped_ids(trimmed);
    let mut expected: Vec<String> =
        (0..).flat_map(|round| AGENTS.map(|id| format!("{id}-row-{round}"))).take(200 + 1).collect();
    dropped.sort_unstable();
    expected.sort_unstable();
    assert_eq!(dropped, expected);
    assert!(trimmed.activities.iter().all(|row| row.agent_id.is_some() || row.id.starts_with("start-")));
    assert_eq!(rows_of(trimmed, None).len(), AGENTS.len(), "the anchors all stay");
}

/// messages trim past 2 000 + 200 without touching the activities, pending or roster
#[test]
fn messages_trim_past_2_000_200_without_touching_the_activities_pending_or_roster() {
    reset();
    let mut events = vec![
        created(),
        session_set(ThreadSessionStatus::Running, Some("T-1")),
        appended(activity_with_id("task.started", agent_task("ag", json!({})), "anchor")),
        appended(activity("approval.requested", json!({ "requestId": "r1", "requestType": "command_execution_approval" }))),
    ];
    events.extend((0..2_000 + 200).map(message));
    let after = apply_domain_event(fold_thread(&events), &message(2_000 + 200));
    assert_eq!(after.items.len() - after.activities.len(), 2_000);
    assert_eq!(items_dropped_by_retention(&after).len(), 200 + 1);
    assert!(items_dropped_by_retention(&after).iter().all(|item| item.kind() == "message"));
    let kinds: Vec<_> = after.activities.iter().map(|row| row.activity_kind.as_str()).collect();
    assert_eq!(kinds, ["task.started", "approval.requested"]);
    let approvals: Vec<_> = after.pending.approvals.iter().map(|entry| entry.request_id.as_str()).collect();
    assert_eq!(approvals, ["r1"]);
    let roster: Vec<_> = after.roster.iter().map(|agent| (agent.id.as_str(), agent.status.as_str())).collect();
    assert_eq!(roster, [("ag", "running")]);
    assert_eq!(after.items.iter().find(|item| item.kind() == "message").unwrap().id(), "m-201");
    assert_eq!(after.evicted, evicted(false, true));
}

/// a trim cuts every class at once, whichever one tripped it
#[test]
fn a_trim_cuts_every_class_at_once_whichever_one_tripped_it() {
    reset();
    // Messages past their LIMIT but inside their slack, parent rows past their LIMIT but inside theirs: the parent trigger fires, and the
    // one trim cuts both back to their limits.
    let mut events = vec![created()];
    events.extend((0..2_000 + 100).map(message));
    events.extend((0..500 + 50).map(parent_row));
    let before = fold_thread(&events);
    assert_eq!(before.evicted, None, "no class passed its slack yet");
    let after = apply_domain_event(before, &parent_row(500 + 50));
    assert_eq!(after.activities.len(), 500);
    assert_eq!(after.items.len() - after.activities.len(), 2_000);
    assert_eq!(after.evicted, evicted(true, true));
}

/// more open questions than the slack keep the trigger on without dropping them — time, never correctness
#[test]
fn more_open_questions_than_the_slack_keep_the_trigger_on_without_dropping_them_time_never_correctness() {
    reset();
    let mut events = vec![created()];
    // 60 open message-mode questions, then enough rows to pass the trigger.
    events.extend((0..50 + 10).map(|index| {
        let question = json!({
            "requestId": format!("q-{index}"),
            "responseMode": "message",
            "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }]
        });
        appended(activity_with_id("user-input.requested", question, &format!("ask-{index}")))
    }));
    events.extend((0..500).map(parent_row));
    let states = states_of(&events);
    let last = states.last().unwrap();
    // The questions count toward the trigger (60 + 500 > 550) but the trim keeps them, and it finds nothing else old enough to drop: the
    // arrays stay shared and nothing reads as evicted.
    assert!(!states.iter().any(trims));
    assert_eq!(last.activities.len(), 50 + 10 + 500);
    assert_eq!(last.evicted, None);
    assert_eq!(last.pending.user_inputs.len(), 50 + 10);
    let next = apply_domain_event(last.clone(), &parent_row(500));
    assert_eq!(dropped_ids(&next), ["p-0"], "each further row now trims the oldest droppable one, exactly as per-event retention did");
    assert_eq!(next.pending.user_inputs.len(), 50 + 10);
}

/// compaction markers are exempt in the parent window only
#[test]
fn compaction_markers_are_exempt_in_the_parent_window_only() {
    reset();
    let compacted = || json!({ "state": "compacted" });
    let mut events = vec![
        created(),
        appended(activity_with_id("context-compaction", compacted(), "parent-marker")),
        appended(owned("context-compaction", compacted(), "agent-marker", Some("ag"))),
    ];
    events.extend((0..300).map(parent_row));
    events.extend((0..200 + 50).map(|index| agent_row("ag", index)));
    let state = fold_thread(&events);
    assert!(holds(&state, "parent-marker"), "the parent's marker stays");
    assert!(!holds(&state, "agent-marker"), "an agent-owned marker is an ordinary row of its agent's window");
}

/// the legacy compaction marker is kept whatever its age, as context-compaction is; any other thread.state.changed is an ordinary row
#[test]
fn the_legacy_compaction_marker_is_kept_whatever_its_age_as_context_compaction_is_any_other_thread_state_changed_is_an_ordinary_row() {
    reset();
    let state_row = |id: &str, payload: Value, agent_id: Option<&str>| appended(owned("thread.state.changed", payload, id, agent_id));
    let mut events = vec![
        created(),
        // What an older log wrote for a settled compaction: the oldest row of all.
        state_row("legacy-marker", json!({ "state": "compacted", "beforeTokens": 90_000, "afterTokens": 9_000 }), None),
        // The same kind saying anything else is no marker (`compaction`).
        state_row("state-running", json!({ "state": "running" }), None),
        state_row("state-compacting", json!({ "state": "compacting" }), None),
        state_row("state-none", json!({}), None),
        // A subagent's own legacy marker is an ordinary row of its agent's window.
        state_row("agent-legacy-marker", json!({ "state": "compacted" }), Some("ag")),
    ];
    events.extend((0..200).map(|index| agent_row("ag", index)));
    // The marker counts in no class: beside the three other state rows, this fills the parent with exactly its limit plus slack of
    // droppable rows.
    let fill = 500 + 50 - 3;
    events.extend((0..fill).map(parent_row));
    let states = states_of(&events);
    assert!(!states.iter().any(trims), "the legacy marker is no droppable row: the parent has not passed its trigger");
    let before = states.last().unwrap();
    assert_eq!(before.evicted, None);

    // One row more: one trim cuts every class back to its limit.
    let after = apply_domain_event(before.clone(), &parent_row(fill));
    let mut expected: Vec<String> =
        ["state-running", "state-compacting", "state-none", "agent-legacy-marker"].map(str::to_owned).into();
    expected.extend(ids("p-", 0..50 - 2));
    assert_eq!(
        dropped_ids(&after),
        expected,
        "the other states go with the oldest parent rows, the agent's marker with its agent's window"
    );
    assert_eq!(after.activities[0].id, "legacy-marker", "the parent's legacy marker stays, still the oldest row");
    assert_eq!(rows_of(&after, None).len(), 500 + 1, "the parent's last 500 rows, plus its marker");
    // However many trims follow.
    let mut state = after;
    let mut trimmed = 0;
    for index in fill + 1..=fill + 3 * (50 + 1) {
        state = apply_domain_event(state, &parent_row(index));
        trimmed += usize::from(trims(&state));
    }
    assert_eq!(trimmed, 3);
    assert_eq!(state.activities[0].id, "legacy-marker");
}

// ---------------------------------------------------------------------------
// Running work keeps its opening row (`FOLD_SNAPSHOT_VERSION` 4)
// ---------------------------------------------------------------------------

/// A lifecycle row of the call `tool_use_id` (its start, an update, its end).
fn call_row(kind: &str, tool_use_id: &str, id: &str, agent_id: Option<&str>) -> Rc<ThreadActivityItem> {
    let payload = json!({ "itemType": "command_execution", "toolUseId": tool_use_id, "title": "npm run build" });
    Rc::new(ThreadActivityItem { tone: ThreadActivityTone::Tool, ..owned(kind, payload, id, agent_id) })
}

/// Output chunk `index` of the call `tool_use_id`: one `tool.output` row per ingestion flush, a fresh id each.
fn chunk_row(tool_use_id: &str, index: usize, agent_id: Option<&str>) -> DomainEvent {
    let payload = json!({ "toolUseId": tool_use_id, "streamKind": "command_output", "delta": format!("line {index}\n") });
    appended(ThreadActivityItem {
        tone: ThreadActivityTone::Tool,
        summary: "Tool output".into(),
        ..owned("tool.output", payload, &format!("{tool_use_id}-chunk-{index}"), agent_id)
    })
}

fn running() -> DomainEvent {
    session_set(ThreadSessionStatus::Running, Some("T-1"))
}

/// The start of a background shell on the roster, a parent row.
fn shell_start() -> Rc<ThreadActivityItem> {
    let payload = json!({
        "taskId": "sh1",
        "agentKind": "background",
        "taskType": "local_bash",
        "isBackgrounded": true,
        "description": "npm run dev"
    });
    Rc::new(activity_with_id("task.started", payload, "shell-start"))
}

/// The first step at or after `from` whose state no longer holds the row `id`.
fn lost_at(states: &[ThreadFoldState], id: &str, from: usize) -> Option<usize> {
    (from..states.len()).find(|&step| !holds(&states[step], id))
}

/// a running parent call keeps its opening row through 1 200 of its own chunks, and the window stays bounded
#[test]
fn a_running_parent_call_keeps_its_opening_row_through_1_200_of_its_own_chunks_and_the_window_stays_bounded() {
    reset();
    let mut events = vec![created(), running(), appended(call_row("tool.started", "build", "build-start", None))];
    events.extend((1..=1_200).map(|index| chunk_row("build", index, None)));
    let states = states_of(&events);
    assert_eq!(lost_at(&states, "build-start", 2), None, "the opening row was dropped");
    assert!(states.iter().all(|state| state.activities.len() <= 552), "the limit, its slack and the kept row");
    let trimmed = states.iter().filter(|state| trims(state)).count();
    assert!(trimmed >= 12, "trims: {trimmed}");
    assert_eq!(states.last().unwrap().activities[0].id, "build-start", "still the oldest row");
}

/// a running agent-owned call keeps its opening row through 1 200 of its own chunks in a busy thread
#[test]
fn a_running_agent_owned_call_keeps_its_opening_row_through_1_200_of_its_own_chunks_in_a_busy_thread() {
    reset();
    let mut events = vec![created(), running()];
    // Past the gate first: the agent's own window trims from its 251st row.
    events.extend((0..520).map(parent_row));
    let from = events.len();
    events.push(appended(call_row("tool.started", "bgshell:sh1", "shell-call", Some("sh1"))));
    events.extend((1..=1_200).map(|index| chunk_row("bgshell:sh1", index, Some("sh1"))));
    let states = states_of(&events);
    assert_eq!(lost_at(&states, "shell-call", from), None, "the opening row was dropped");
    assert!(
        states.iter().all(|state| rows_of(state, Some("sh1")).len() <= 200 + 50),
        "the agent's window stays within its limit and slack"
    );
    assert!(states.iter().filter(|state| trims(state)).count() >= 15);
}

/// a running agent-owned call keeps its opening row under the ceiling across agents, where its older chunk goes
#[test]
fn a_running_agent_owned_call_keeps_its_opening_row_under_the_ceiling_across_agents_where_its_older_chunk_goes() {
    reset();
    let mut events = vec![
        created(),
        running(),
        appended(call_row("tool.started", "bgshell:sh1", "shell-call", Some("sh1"))),
        chunk_row("bgshell:sh1", 1, Some("sh1")),
    ];
    // Twelve agents, each inside its own window, together past the ceiling.
    events.extend((0..200).flat_map(|round| AGENTS.map(|id| agent_row(id, round))));
    let states = states_of(&events);
    assert_eq!(lost_at(&states, "shell-call", 2), None, "the opening row was dropped");
    let first_trim = states.iter().find(|state| trims(state)).expect("the ceiling trims");
    assert!(
        dropped_ids(first_trim).contains(&"bgshell:sh1-chunk-1"),
        "the ceiling reached past the opening row: the call's own chunk, the next oldest row, went"
    );
    assert!(states.iter().all(|state| agent_rows(state) <= 2_000 + 200));
}

fn once_closed_the_next_trim_drops_the_opening_row(closer: &str) {
    reset();
    let mut events = vec![created(), running(), appended(call_row("tool.started", "build", "build-start", None))];
    events.extend((1..=700).map(|index| chunk_row("build", index, None)));
    let closed_at = events.len();
    events.push(appended(call_row(closer, "build", "build-end", None)));
    events.extend((0..50 + 10).map(parent_row));
    let states = states_of(&events);
    let trim_steps: Vec<usize> = (0..states.len()).filter(|&step| trims(&states[step])).collect();
    assert!(trim_steps.iter().filter(|step| **step < closed_at).count() >= 3, "trims reached past it while it ran");
    let dropped_at = states.iter().position(|state| dropped_ids(state).contains(&"build-start"));
    assert!(dropped_at.is_some(), "the closed call's opening is dropped");
    assert_eq!(dropped_at, trim_steps.iter().copied().find(|step| *step >= closed_at), "dropped by the first trim once it closed");
    assert_eq!(lost_at(&states, "build-start", 2), dropped_at, "and held until then");
}

/// once a tool.completed closes the call, the next trim drops its opening row, and no trim before it did
#[test]
fn once_a_tool_completed_closes_the_call_the_next_trim_drops_its_opening_row_and_no_trim_before_it_did() {
    once_closed_the_next_trim_drops_the_opening_row("tool.completed");
}

/// once a tool.denied closes the call, the next trim drops its opening row, and no trim before it did
#[test]
fn once_a_tool_denied_closes_the_call_the_next_trim_drops_its_opening_row_and_no_trim_before_it_did() {
    once_closed_the_next_trim_drops_the_opening_row("tool.denied");
}

fn the_window_keeps_the_16_most_recently_active_openings(agent_id: Option<&str>, limit: usize, slack: usize) {
    reset();
    let mut events = vec![created(), running()];
    if agent_id.is_some() {
        events.extend((0..520).map(parent_row));
    }
    // The streaming call opened FIRST: ranked by its opening it would be the first pushed out; ranked by its last activity it is the one
    // kept.
    let from = events.len();
    events.push(appended(call_row("tool.started", "stream", "stream-start", agent_id)));
    let quiet = ids("quiet-start-", 0..40);
    events.extend(quiet.iter().enumerate().map(|(index, id)| {
        appended(call_row("tool.started", &format!("quiet-{index}"), id, agent_id))
    }));
    events.extend((1..=1_200).map(|index| chunk_row("stream", index, agent_id)));
    let states = states_of(&events);
    assert_eq!(lost_at(&states, "stream-start", from), None, "the streaming call's opening row was dropped");
    let mut trimmed = 0;
    let mut previous_trim: Option<usize> = None;
    for (step, state) in states.iter().enumerate() {
        let dropped = items_dropped_by_retention(state).iter().filter(|item| item.kind() == "activity" && item.agent_id() == agent_id).count();
        if dropped == 0 {
            continue;
        }
        trimmed += 1;
        assert!(dropped >= slack - 16, "step {step}: the trim freed {dropped} rows");
        assert!(previous_trim.is_none_or(|previous| step - previous >= slack - 16), "step {step}: a trim too soon after {previous_trim:?}");
        previous_trim = Some(step);
        // All the trim kept past the window's newest rows: at most 16 openings.
        let rows = rows_of(state, agent_id);
        let kept_past = &rows[..rows.len() - limit];
        assert!(kept_past.len() <= 16, "step {step}: {} rows kept past the window", kept_past.len());
        assert!(kept_past.iter().all(|row| row.activity_kind == "tool.started"), "step {step}: only openings");
    }
    assert!(trimmed >= 15, "trims: {trimmed}");
    let mut expected = vec!["stream-start"];
    expected.extend(quiet[quiet.len() - 15..].iter().map(String::as_str));
    let openings: Vec<_> = rows_of(states.last().unwrap(), agent_id)
        .into_iter()
        .filter(|row| row.activity_kind == "tool.started")
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(openings, expected, "the openings kept: the streaming call's, then those of the 15 quiet calls opened last");
}

/// the parent window keeps the openings of the 16 most recently active open calls behind its cut: a streaming call outranks 40 opened
/// after it and left quiet, and every trim frees its slack minus 16
#[test]
fn the_parent_window_keeps_the_openings_of_the_16_most_recently_active_open_calls_behind_its_cut() {
    the_window_keeps_the_16_most_recently_active_openings(None, 500, 50);
}

/// the agent window keeps the openings of the 16 most recently active open calls behind its cut: a streaming call outranks 40 opened
/// after it and left quiet, and every trim frees its slack minus 16
#[test]
fn the_agent_window_keeps_the_openings_of_the_16_most_recently_active_open_calls_behind_its_cut() {
    the_window_keeps_the_16_most_recently_active_openings(Some("ag"), 200, 50);
}

/// a burst of calls in flight inside the window takes no slot from an old quiet shell's start: a window's cap ranks only the openings its
/// cut would drop
#[test]
fn a_burst_of_calls_in_flight_inside_the_window_takes_no_slot_from_an_old_quiet_shell_s_start() {
    reset();
    // A dev server started first and went quiet; its start is a parent row.
    let mut events = vec![created(), running(), appended(shell_start())];
    events.extend((0..520).map(parent_row));
    // Twenty calls in flight at once, each more recently active than the shell.
    let burst = ids("burst-start-", 0..20);
    events.extend(burst.iter().enumerate().map(|(index, id)| appended(call_row("tool.started", &format!("burst-{index}"), id, None))));
    // Enough rows to take the parent past its limit plus slack once, the burst inside its newest 500.
    events.extend((520..530).map(parent_row));
    let states = states_of(&events);
    assert_eq!(states.iter().position(trims), Some(events.len() - 1), "one trim, at the last row");
    let trimmed = states.last().unwrap();
    assert!(holds(trimmed, "shell-start"), "the shell's start is kept: the one opening the cut would drop");
    assert!(burst.iter().all(|id| holds(trimmed, id)), "the burst is inside the window anyway");
    assert_eq!(trimmed.roster.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["sh1"], "the shell stays on the roster");
}

/// the ceiling's slots go to openings that survived their own window: those an agent's own cap dropped take none
#[test]
fn the_ceiling_s_slots_go_to_openings_that_survived_their_own_window_those_an_agent_s_own_cap_dropped_take_none() {
    reset();
    let mut events = vec![created(), running()];
    // `count` calls `agent_id` opened and left open; their opening rows' ids.
    let mut open = |agent_id: &str, count: usize| {
        let opened = ids(&format!("{agent_id}-start-"), 0..count);
        events.extend(opened.iter().enumerate().map(|(index, id)| {
            appended(call_row("tool.started", &format!("{agent_id}-call-{index}"), id, Some(agent_id)))
        }));
        opened
    };
    // Sixty calls four agents opened first and left open, each inside its own window: the oldest rows the ceiling reaches.
    let quiet: Vec<String> = ["b0", "b1", "b2", "b3"].into_iter().flat_map(|agent_id| open(agent_id, 15)).collect();
    // Thirty calls agent `a` opened next, all more recently active than the quiet ones by the end.
    let busy = open("a", 30);
    // Twelve more agents, each inside its own window.
    let others = ids("c", 0..12);
    events.extend((0..150).flat_map(|round| others.iter().map(move |id| agent_row(id, round))));
    // Agent `a`'s own rows put its thirty openings behind its newest 200; then its calls print, and its 251st row trims its window (its cap
    // keeps sixteen openings) with the rows across agents past the ceiling.
    events.extend((0..200).map(|index| agent_row("a", 1_000 + index)));
    events.extend((0..21).map(|index| chunk_row(&format!("a-call-{index}"), index, Some("a"))));
    let states = states_of(&events);
    assert_eq!(states.iter().position(trims), Some(events.len() - 1), "one trim, at the last row");
    let trimmed = states.last().unwrap();
    let held = |rows: &[String]| rows.iter().filter(|id| holds(trimmed, id)).count();
    assert_eq!(held(&busy), 16, "agent a's own cap kept sixteen of its thirty openings");
    assert_eq!(
        held(&quiet),
        64 - 16,
        "the ceiling's other 48 slots went to the quiet agents' openings, not to the fourteen agent a's cap dropped"
    );
}

/// a running background shell keeps its task.started through 600 parent rows, so the roster keeps it; once it ends, a trim drops it
#[test]
fn a_running_background_shell_keeps_its_task_started_through_600_parent_rows_so_the_roster_keeps_it_once_it_ends_a_trim_drops_it() {
    reset();
    let call = call_row("tool.started", "bgshell:sh1", "shell-call", Some("sh1"));
    let mut events = vec![created(), running(), appended(shell_start()), appended(call)];
    for index in 0..600 {
        events.push(parent_row(index));
        // The shell's own output, in its own window.
        if index % 10 == 0 {
            events.push(chunk_row("bgshell:sh1", index, Some("sh1")));
        }
    }
    let states = states_of(&events);
    assert!(states.iter().any(trims), "the parent window trims");
    let roster_lost = states[2..].iter().position(|state| !state.roster.iter().any(|row| row.id == "sh1"));
    assert_eq!(roster_lost, None, "the roster lost the shell");
    assert_eq!(lost_at(&states, "shell-start", 2), None);
    assert_eq!(lost_at(&states, "shell-call", 3), None);
    let while_running = states.last().unwrap();
    let roster: Vec<_> =
        while_running.roster.iter().map(|row| (row.id.as_str(), row.agent_kind.as_str(), row.status.as_str())).collect();
    assert_eq!(roster, [("sh1", "background", "running")]);

    // Ended, its start is an ordinary row again: the next trim drops it, and the roster reads the end.
    let end = json!({ "taskId": "sh1", "agentKind": "background", "status": "completed" });
    let mut state = apply_domain_event(while_running.clone(), &appended(activity_with_id("task.completed", end, "shell-end")));
    state = apply_domain_event(state, &appended(call_row("tool.completed", "bgshell:sh1", "shell-call-end", Some("sh1"))));
    let mut dropped_start = false;
    for index in 600..600 + 50 + 10 {
        state = apply_domain_event(state, &parent_row(index));
        dropped_start |= dropped_ids(&state).contains(&"shell-start");
    }
    assert!(dropped_start, "a trim dropped the ended shell's start");
    let roster: Vec<_> = state.roster.iter().map(|row| (row.id.as_str(), row.status.as_str())).collect();
    assert_eq!(roster, [("sh1", "completed")]);
}

// ---------------------------------------------------------------------------
// `evicted` and `items_dropped_by_retention`
// ---------------------------------------------------------------------------

/// evicted: absent until a trim drops something, then only ever grows, and survives a rewind
#[test]
fn evicted_absent_until_a_trim_drops_something_then_only_ever_grows_and_survives_a_rewind() {
    reset();
    let mut events = vec![created(), sent("u1", ThreadMessageRole::User, "go", false, None), turn_start("u1"), running()];
    // Rows of the running turn, so the rewind below has something to remove.
    let turn_row = |index: usize| {
        let row = activity_with_id("tool.completed", json!({ "toolUseId": format!("p{index}") }), &format!("p-{index}"));
        appended(ThreadActivityItem { turn_id: Some("T-1".into()), ..row })
    };
    events.extend((0..=500 + 50).map(turn_row));
    let states = states_of(&events);
    assert_eq!(create_empty_thread_state().evicted, None);
    let (last, before) = states.split_last().unwrap();
    assert!(before.iter().all(|state| state.evicted.is_none()));
    assert_eq!(last.evicted, evicted(true, false));

    // A later activity trim preserves flags; a message trim adds its flag.
    let mut state = last.clone();
    for index in 0..=50 {
        state = apply_domain_event(state, &turn_row(1_000 + index));
    }
    assert!(trims(&state), "a second trim ran");
    assert_eq!(state.evicted, evicted(true, false));
    for index in 0..=2_000 + 200 {
        state = apply_domain_event(state, &message(index));
    }
    assert_eq!(state.evicted, evicted(true, true));

    // A rewind removes rows, but it is not retention: nothing reads as dropped by it, and what retention evicted stays evicted.
    let rewound = apply_domain_event(state.clone(), &ev(ThreadRevertedPayload { turn_count: 0, origin: rt::Origin::new() }));
    assert!(rewound.activities.len() < state.activities.len(), "the rewind removed rows");
    assert!(!trims(&rewound));
    assert_eq!(rewound.evicted, evicted(true, true));

    // It rides the snapshot; the side table does not.
    let restored = deserialize_fold_state(rt::json::parse(&rt::json::stringify(&serialize_fold_state(&state))).unwrap()).unwrap();
    assert_eq!(restored.evicted, evicted(true, true));
    assert!(!trims(&restored));
}

/// itemsDroppedByRetention: exactly the rows the step's trim removed, in list order, and stable
#[test]
fn items_dropped_by_retention_exactly_the_rows_the_step_s_trim_removed_in_list_order_and_stable() {
    reset();
    let key_of = |item: &ThreadItem| format!("{}:{}", item.kind(), item.id());
    // Every row is appended once and never updated, so each one must either be in the final window or have been dropped by exactly one
    // step: the dropped rows, step by step, then the window, are the whole log in order.
    let mut log = vec![];
    let mut dropped = vec![];
    let mut state = apply_domain_event(create_empty_thread_state(), &created());
    for index in 0..1_400 {
        let event = if index % 3 == 0 {
            log.push(format!("message:m-{index}"));
            message(index)
        } else {
            log.push(format!("activity:p-{index}"));
            parent_row(index)
        };
        let next = apply_domain_event(state.clone(), &event);
        // Every dropped row was in the previous window, and is gone now.
        for item in items_dropped_by_retention(&next) {
            let key = key_of(item);
            assert!(state.items.iter().any(|row| key_of(row) == key), "a dropped row comes from the window it left");
            assert!(!next.items.iter().any(|row| key_of(row) == key));
            dropped.push(key);
        }
        state = next;
    }
    assert!(!dropped.is_empty());
    // Activities leave oldest first, and so, separately, do messages.
    let window: Vec<String> = state.items.iter().map(key_of).collect();
    for kind in ["activity:", "message:"] {
        let of_kind = |keys: &[String]| keys.iter().filter(|key| key.starts_with(kind)).cloned().collect::<Vec<_>>();
        assert_eq!([of_kind(&dropped), of_kind(&window)].concat(), of_kind(&log), "{kind}");
    }
    assert!(!trims(&create_empty_thread_state()));
}
