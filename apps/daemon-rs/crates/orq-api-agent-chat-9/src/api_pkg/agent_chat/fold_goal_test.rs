//! Port of packages/api/src/agent-chat/fold.goal.test.ts: the fold's goal. The last `goal.updated` row that parses
//! wins, a row that does not is still appended but moves nothing, and nothing else (not retention, not a rewind) ever touches it:
//! it is the provider's state, not the conversation's.
use super::super::test_helpers::*;
use super::*;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::{AgentGoal, AgentGoalStatus};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{ThreadMetaUpdatedPayload, ThreadRevertedPayload};
use serde_json::json;

fn ship() -> AgentGoal {
    AgentGoal {
        rounds: Some(0.0),
        set_at: Some("2026-09-24T10:00:00.000Z".into()),
        ..AgentGoal::new("Ship the release", AgentGoalStatus::Active)
    }
}

fn goal_json(goal: &AgentGoal) -> Value {
    serde_json::to_value(goal).unwrap()
}

/// One `goal.updated` row as ingestion writes it.
fn goal_row(payload: Value) -> DomainEvent {
    appended(activity(GOAL_ACTIVITY_KIND, payload))
}

/// `goalRow({ goal: SHIP, change: "set" })`.
fn set_ship() -> DomainEvent {
    goal_row(json!({ "goal": goal_json(&ship()), "change": "set" }))
}

fn row_of(event: &DomainEvent) -> &ThreadActivityItem {
    event.as_activity_appended().unwrap().payload.activity.as_ref()
}

/// `{ ...SHIP, updatedAt }`, as `state.goal` holds it.
fn shipped(updated_at: &str) -> Option<Option<ThreadGoal>> {
    Some(Some(ThreadGoal { goal: ship(), updated_at: updated_at.into() }))
}

fn goal_of(state: &ThreadFoldState) -> &ThreadGoal {
    state.goal.as_ref().unwrap().as_ref().unwrap()
}

fn tool_row(index: usize) -> DomainEvent {
    appended(activity_with_id("tool.completed", json!({ "toolUseId": format!("tu-{index}") }), &format!("tool-{index}")))
}

fn prompt(turn: usize) -> [DomainEvent; 3] {
    let message_id = format!("user:{turn}");
    [
        sent(&message_id, ThreadMessageRole::User, &format!("ask {turn}"), false, None),
        turn_start(&message_id),
        session_set(ThreadSessionStatus::Running, Some(&format!("T-{turn}"))),
    ]
}

// --- derivation ---

/// a goal.updated row sets the goal, stamped with the ROW's updatedAt, and is appended as usual
#[test]
fn a_goal_row_sets_the_goal_with_the_rows_stamp() {
    reset();
    let head = created();
    let set = appended(ThreadActivityItem {
        id: "goal-1".into(),
        turn_id: Some("T-1".into()),
        created_at: "2026-09-24T10:00:00.000Z".into(),
        updated_at: "2026-09-24T10:00:05.000Z".into(),
        ..activity(GOAL_ACTIVITY_KIND, json!({ "goal": goal_json(&ship()), "change": "set" }))
    });
    let state = fold_thread([&head, &set]);
    assert_eq!(state.goal, shipped("2026-09-24T10:00:05.000Z"));
    assert_eq!(state.items.iter().map(ThreadItem::id).collect::<Vec<_>>(), ["goal-1"], "the row itself is an ordinary activity");
    assert_eq!(state.activities[0].as_ref(), row_of(&set));
}

/// the last row wins, a null goal clears it, and a cleared thread can set another
#[test]
fn the_last_row_wins_and_a_null_goal_clears_it() {
    reset();
    let checked = AgentGoal { rounds: Some(1.0), last_check: Some("tests still fail".into()), ..ship() };
    let mut state =
        fold_thread([created(), set_ship(), goal_row(json!({ "goal": goal_json(&checked), "change": "checked" }))]);
    assert_eq!(goal_of(&state).goal, checked);

    let complete = AgentGoal { status: AgentGoalStatus::Complete, ..checked };
    state = apply_domain_event(state, &goal_row(json!({ "goal": null, "change": "achieved", "previous": goal_json(&complete) })));
    assert_eq!(state.goal, Some(None));

    state = apply_domain_event(
        state,
        &goal_row(json!({ "goal": { "objective": "Write the changelog", "status": "active" }, "change": "set" })),
    );
    assert_eq!(goal_of(&state).objective, "Write the changelog");
    assert_eq!(goal_of(&state).status, AgentGoalStatus::Active);
}

/// a row that does not parse leaves the goal as it was — and is still appended
#[test]
fn a_row_that_does_not_parse_leaves_the_goal() {
    reset();
    let before = fold_thread([created(), set_ship()]);
    let unparseable = [
        goal_row(json!({ "goal": { "objective": "", "status": "active" }, "change": "set" })),
        goal_row(json!({ "goal": goal_json(&ship()), "change": "exploded" })),
        goal_row(json!({ "goal": { "objective": "x", "status": "done" }, "change": "set" })),
        goal_row(json!({ "change": "cleared" })),
        goal_row(json!("not a payload")),
        goal_row(Value::Null),
    ];
    let mut state = before.clone();
    for event in &unparseable {
        state = apply_domain_event(state, event);
        assert_eq!(state.goal, before.goal, "malformed updates leave the prior goal intact");
    }
    assert_eq!(state.items.len(), before.items.len() + unparseable.len());
    assert_eq!(state.activities.len(), before.activities.len() + unparseable.len());
}

/// only a goal.updated row moves the goal
#[test]
fn only_a_goal_updated_row_moves_the_goal() {
    reset();
    let before = fold_thread([created(), set_ship()]);
    let other = json!({ "goal": { "objective": "Something else", "status": "paused" }, "change": "set" });
    let mut state = before.clone();
    for event in [
        appended(activity("goal.status", other.clone())),
        appended(activity("goal.command.failed", other.clone())),
        appended(activity("runtime.warning", other)),
        sent("m-goal", ThreadMessageRole::User, "/goal Something else", false, None),
        session_set(ThreadSessionStatus::Stopped, None),
    ] {
        state = apply_domain_event(state, &event);
        assert_eq!(state.goal, before.goal, "{}", event.type_name());
    }
}

/// the fold keeps the PARSED goal: bad optional fields and unknown keys never reach it
#[test]
fn the_fold_keeps_the_parsed_goal() {
    reset();
    let head = created();
    let mut goal = goal_json(&ship());
    goal["rounds"] = json!(-1);
    goal["junk"] = json!(true);
    let row = goal_row(json!({ "goal": goal, "change": "set", "extra": 1 }));
    let state = fold_thread([&head, &row]);
    let clean = AgentGoal { rounds: None, ..ship() };
    assert_eq!(state.goal, Some(Some(ThreadGoal { goal: clean, updated_at: row_of(&row).updated_at.clone() })));
    // The row keeps what it was given; only the derived state is cleaned.
    assert_eq!(state.items[0].as_activity().unwrap().as_ref(), row_of(&row));
}

/// a goal row replaced in place still decides the goal
#[test]
fn a_goal_row_replaced_in_place_still_decides() {
    reset();
    let head = created();
    let paused = AgentGoal { status: AgentGoalStatus::Paused, ..ship() };
    let first = activity_with_id(GOAL_ACTIVITY_KIND, json!({ "goal": goal_json(&ship()), "change": "set" }), "goal-row");
    let again = activity_with_id(GOAL_ACTIVITY_KIND, json!({ "goal": goal_json(&paused), "change": "paused" }), "goal-row");
    let state = fold_thread([head, appended(first), appended(again)]);
    assert_eq!(state.items.len(), 1, "one row, replaced");
    assert_eq!(goal_of(&state).status, AgentGoalStatus::Paused);
}

// --- what never touches it ---

/// retention never drops the goal, even once its row has aged out of the window
#[test]
fn retention_never_drops_the_goal() {
    reset();
    let mut events = vec![created()];
    let set = appended(activity_with_id(GOAL_ACTIVITY_KIND, json!({ "goal": goal_json(&ship()), "change": "set" }), "goal-1"));
    let updated_at = row_of(&set).updated_at.clone();
    events.push(set);
    // The approved design's numbers, independent of the production constants.
    events.extend((0..500 + 50 + 10).map(tool_row));
    let state = fold_thread(events);
    assert!(!state.items.iter().any(|item| item.id() == "goal-1"), "the row itself aged out");
    assert!(state.evicted.unwrap().activities);
    assert_eq!(state.goal, shipped(&updated_at));
}

/// a rewind never touches the goal, even when it removes the row that set it
#[test]
fn a_rewind_never_touches_the_goal() {
    reset();
    let mut events = vec![created()];
    events.extend(prompt(1));
    events.push(session_set(ThreadSessionStatus::Ready, None));
    events.extend(prompt(2));
    let set = appended(ThreadActivityItem {
        turn_id: Some("T-2".into()),
        ..activity_with_id(GOAL_ACTIVITY_KIND, json!({ "goal": goal_json(&ship()), "change": "set" }), "goal-1")
    });
    let updated_at = row_of(&set).updated_at.clone();
    events.extend([set, session_set(ThreadSessionStatus::Ready, None), ev(ThreadRevertedPayload { turn_count: 1, origin: rt::Origin::new() })]);
    let state = fold_thread(events);
    assert!(!state.items.iter().any(|item| item.id() == "goal-1"), "the rewind removed the row");
    assert_eq!(state.turns.iter().map(|turn| turn.turn_id.as_deref()).collect::<Vec<_>>(), [Some("T-1")]);
    assert_eq!(state.goal, shipped(&updated_at));

    let to_zero = apply_domain_event(state, &ev(ThreadRevertedPayload { turn_count: 0, origin: rt::Origin::new() }));
    assert_eq!(to_zero.goal, shipped(&updated_at));
}

// --- the snapshot ---

/// toThreadSnapshot carries the goal, and null when there is none
#[test]
fn to_thread_snapshot_carries_the_goal() {
    reset();
    assert_eq!(to_thread_snapshot(&fold_thread([created()])).unwrap().goal, Some(None));
    let state = fold_thread([created(), set_ship()]);
    assert_eq!(to_thread_snapshot(&state).unwrap().goal, shipped(&state.activities[0].updated_at));
}

/// a state built before goals existed still folds, and its missing goal reads as null
#[test]
fn a_state_built_before_goals_still_folds() {
    reset();
    let legacy = ThreadFoldState { goal: None, ..fold_thread([created()]) };
    let renamed = ThreadMetaUpdatedPayload { title: Some("Renamed".into()), ..Default::default() };
    let next = apply_domain_event(legacy, &ev(renamed));
    assert_eq!(to_thread_snapshot(&next).unwrap().goal, Some(None));
    let with_goal = apply_domain_event(next, &set_ship());
    assert_eq!(goal_of(&with_goal).objective, ship().objective);
}
