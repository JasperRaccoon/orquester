//! Port of apps/daemon/src/agent-host/adapters/codex/goal.test.ts
//!
//! The provider's goal, pure logic (goals §3.2, §6, §6.2): mapping a `ThreadGoal` onto the normalised `AgentGoal`, naming each change, the
//! progress throttle, the resume snapshot and its carry, the stale-response guard, and the normaliser arms that feed them.
use super::super::test_support::{normaliser, notify, payload, type_of};
use super::*;
use orq_adapter_codex_3::agent_host::adapters::codex::goal::{CodexGoalTrackerOptions, codex_goal_carry};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, AgentGoalChange};

fn with(mut base: Value, overrides: Value) -> Value {
    for (key, value) in overrides.as_object().expect("overrides are an object") {
        base[key.as_str()] = value.clone();
    }
    base
}

/// A `ThreadGoal` exactly as the app-server spells it.
fn codex_goal(overrides: Value) -> Value {
    let base = json!({
        "threadId": "thread-1", "objective": "Make the build green", "status": "active", "tokenBudget": null, "tokensUsed": 0,
        "timeUsedSeconds": 0, "createdAt": 1_789_950_000, "updatedAt": 1_789_950_000,
    });
    with(base, overrides)
}

/// The same goal, normalised: what the fold holds and the tracker compares.
fn goal(overrides: Value) -> AgentGoal {
    let base = json!({
        "objective": "Make the build green", "status": "active", "tokensUsed": 0, "tokenBudget": null, "elapsedMs": 0,
        "setAt": "2026-09-21T00:20:00.000Z",
    });
    serde_json::from_value(with(base, overrides)).expect("a goal")
}

fn plain() -> AgentGoal {
    goal(json!({}))
}

/// A tracker, and the clock the test moves by hand.
fn tracker(known: Option<AgentGoal>, carry: bool) -> (CodexGoalTracker, impl Fn(i64)) {
    let now = Rc::new(Cell::new(1_000_000));
    let clock = now.clone();
    let goals = CodexGoalTracker::new(CodexGoalTrackerOptions { known, carry, now: Some(Rc::new(move || clock.get())) });
    (goals, move |ms| now.set(now.get() + ms))
}

fn change(update: Option<GoalUpdatedPayload>) -> Option<AgentGoalChange> {
    update.map(|update| update.change)
}

fn update(goal: Option<AgentGoal>, change: AgentGoalChange, previous: Option<AgentGoal>) -> Option<GoalUpdatedPayload> {
    Some(GoalUpdatedPayload { goal, change, previous })
}

// Mapping a ThreadGoal (goals §6.2.1)

/// "maps every Codex status onto the normalised one"
#[test]
fn maps_every_status() {
    let mapped = ["active", "paused", "blocked", "usageLimited", "budgetLimited", "complete"]
        .map(|status| json!(agent_goal_from_codex(&codex_goal(json!({ "status": status }))).map(|goal| goal.status)));
    assert_eq!(json!(mapped), json!(["active", "paused", "blocked", "usage-limited", "budget-limited", "complete"]));
}

/// "carries the counters, seconds as milliseconds and the creation time as ISO"
#[test]
fn carries_the_counters() {
    let mapped = agent_goal_from_codex(&codex_goal(json!({ "tokenBudget": 50_000, "tokensUsed": 12_345, "timeUsedSeconds": 90 })));
    assert_eq!(mapped, Some(goal(json!({ "tokensUsed": 12_345, "tokenBudget": 50_000, "elapsedMs": 90_000 }))));
}

/// "reads nothing it cannot trust as a goal"
#[test]
fn reads_nothing_it_cannot_trust() {
    assert_eq!(agent_goal_from_codex(&codex_goal(json!({ "status": "failedHard" }))), None, "unknown status");
    assert_eq!(agent_goal_from_codex(&codex_goal(json!({ "objective": "" }))), None, "empty objective");
    assert_eq!(agent_goal_from_codex(&codex_goal(json!({ "objective": 7 }))), None, "non-string objective");
    assert_eq!(agent_goal_from_codex(&json!(null)), None);
    assert_eq!(agent_goal_from_codex(&json!("active")), None);
}

/// "drops a malformed counter rather than the whole goal" (a frame has no NaN: `createdAt` is a string here)
#[test]
fn drops_a_malformed_counter() {
    let malformed = codex_goal(json!({ "tokensUsed": -1, "timeUsedSeconds": "90", "createdAt": "NaN", "tokenBudget": "x" }));
    let mapped = agent_goal_from_codex(&malformed).unwrap();
    assert_eq!(json!(mapped), json!({ "objective": "Make the build green", "status": "active" }));
}

// What each update is (goals §6.2.1)

/// "a new goal after a finished one is `set`, not `replaced`"
#[test]
fn a_goal_after_a_finished_one_is_set() {
    // `create_goal` over a complete goal rewrites the row in place with a new creation time: nothing unfinished was replaced.
    let (goals, _) = tracker(Some(goal(json!({ "status": "complete" }))), false);
    let next = goal(json!({ "objective": "Next thing", "setAt": "2026-09-21T14:13:20.000Z" }));
    assert_eq!(change(goals.notified(Some(next))), Some(AgentGoalChange::Set));
}

/// "names each status transition"
#[test]
fn names_each_transition() {
    let cases = [
        ("active", "paused", AgentGoalChange::Paused),
        ("paused", "active", AgentGoalChange::Resumed),
        ("blocked", "active", AgentGoalChange::Resumed),
        ("budget-limited", "active", AgentGoalChange::Resumed),
        ("usage-limited", "active", AgentGoalChange::Resumed),
        ("active", "blocked", AgentGoalChange::Blocked),
        ("active", "budget-limited", AgentGoalChange::Limited),
        ("active", "usage-limited", AgentGoalChange::Limited),
        ("active", "complete", AgentGoalChange::Achieved),
    ];
    for (from, to, change) in cases {
        let (goals, _) = tracker(Some(goal(json!({ "status": from }))), false);
        let next = goal(json!({ "status": to }));
        assert_eq!(goals.notified(Some(next.clone())), update(Some(next), change, None), "{from} → {to}");
    }
}

/// "`cleared` names the goal as it ended, with its latest counters"
#[test]
fn cleared_names_the_goal_as_it_ended() {
    let (goals, advance) = tracker(Some(plain()), false);
    goals.notified(Some(goal(json!({ "tokensUsed": 100 }))));
    advance(1_000);
    // Held back by the throttle, but still the provider's latest word.
    goals.notified(Some(goal(json!({ "tokensUsed": 900 }))));
    assert_eq!(goals.notified(None), update(None, AgentGoalChange::Cleared, Some(goal(json!({ "tokensUsed": 900 })))));
}

// Progress is throttled to one per 30 s (goals §6)

/// "holds a counters-only update back inside the window, and the next due one carries the latest counters"
#[test]
fn holds_progress_back_inside_the_window() {
    let (goals, advance) = tracker(Some(plain()), false);
    assert_eq!(change(goals.notified(Some(goal(json!({ "tokensUsed": 100 }))))), Some(AgentGoalChange::Progress));
    advance(10_000);
    assert_eq!(goals.notified(Some(goal(json!({ "tokensUsed": 200 })))), None);
    advance(19_999);
    assert_eq!(goals.notified(Some(goal(json!({ "tokensUsed": 300 })))), None);
    advance(1);
    let latest = goal(json!({ "tokensUsed": 400 }));
    assert_eq!(goals.notified(Some(latest.clone())), update(Some(latest), AgentGoalChange::Progress, None));
}

/// "never holds back a status change"
#[test]
fn never_holds_back_a_status_change() {
    let (goals, advance) = tracker(Some(plain()), false);
    goals.notified(Some(goal(json!({ "tokensUsed": 100 }))));
    advance(1_000);
    let paused = goal(json!({ "tokensUsed": 150, "status": "paused" }));
    assert_eq!(change(goals.notified(Some(paused))), Some(AgentGoalChange::Paused));
}

/// "an exact repeat of what the thread was told is no row, however late"
#[test]
fn an_exact_repeat_is_no_row() {
    let (goals, advance) = tracker(Some(plain()), false);
    advance(60_000);
    assert_eq!(goals.notified(Some(plain())), None);
}

/// "a held-back update repeated after the window still reaches the thread"
#[test]
fn a_held_back_update_repeated_reaches_the_thread() {
    let (goals, advance) = tracker(Some(plain()), false);
    goals.notified(Some(goal(json!({ "tokensUsed": 100 }))));
    advance(10_000);
    assert_eq!(goals.notified(Some(goal(json!({ "tokensUsed": 200 })))), None);
    advance(30_000);
    assert_eq!(change(goals.notified(Some(goal(json!({ "tokensUsed": 200 }))))), Some(AgentGoalChange::Progress));
}

// The resume snapshot (goals §6.2.2)

/// "the same goal with moved counters is progress"
#[test]
fn a_snapshot_with_moved_counters_is_progress() {
    let (goals, _) = tracker(Some(plain()), false);
    goals.expect_resume_snapshot();
    let moved = goal(json!({ "tokensUsed": 5_000 }));
    assert_eq!(goals.notified(Some(moved.clone())), update(Some(moved), AgentGoalChange::Progress, None));
}

/// "a different goal is `restored`, never the transition it looks like"
#[test]
fn a_different_snapshot_is_restored() {
    let (goals, _) = tracker(Some(plain()), false);
    goals.expect_resume_snapshot();
    let paused = goal(json!({ "status": "paused" }));
    assert_eq!(goals.notified(Some(paused.clone())), update(Some(paused), AgentGoalChange::Restored, None));
}

/// "a goal the fold never saw is `restored`"
#[test]
fn an_unseen_goal_is_restored() {
    let (goals, _) = tracker(None, false);
    goals.expect_resume_snapshot();
    assert_eq!(change(goals.notified(Some(plain()))), Some(AgentGoalChange::Restored));
}

/// "none, while the fold holds an unfinished goal, is `cleared`"
#[test]
fn no_snapshot_goal_clears_an_unfinished_one() {
    let paused = goal(json!({ "status": "paused" }));
    let (goals, _) = tracker(Some(paused.clone()), false);
    goals.expect_resume_snapshot();
    assert_eq!(goals.notified(None), update(None, AgentGoalChange::Cleared, Some(paused)));
    assert_eq!(goals.take_carry(), None);
}

/// "a finished goal is neither carried nor reported cleared"
#[test]
fn a_finished_goal_is_neither_carried_nor_cleared() {
    let (goals, _) = tracker(Some(goal(json!({ "status": "complete" }))), true);
    goals.expect_resume_snapshot();
    assert_eq!(goals.notified(None), None);
    assert_eq!(goals.take_carry(), None);
}

/// "only the FIRST goal notification is the snapshot"
#[test]
fn only_the_first_notification_is_the_snapshot() {
    let (goals, _) = tracker(Some(plain()), false);
    goals.expect_resume_snapshot();
    goals.notified(Some(plain()));
    assert_eq!(change(goals.notified(Some(goal(json!({ "status": "paused" }))))), Some(AgentGoalChange::Paused));
}

// A fresh thread has no goal

/// "reports the fold's unfinished goal cleared"
#[test]
fn a_fresh_thread_clears_the_folds_goal() {
    let (goals, _) = tracker(Some(plain()), false);
    assert_eq!(goals.fresh_thread(), update(None, AgentGoalChange::Cleared, Some(plain())));
}

/// "re-creates it on an account switch"
#[test]
fn a_fresh_thread_carries_the_goal_on_a_switch() {
    let (goals, _) = tracker(Some(plain()), true);
    assert_eq!(goals.fresh_thread(), None);
    assert_eq!(goals.take_carry(), Some(plain()));
}

/// "says nothing when the fold had no goal"
#[test]
fn a_fresh_thread_without_a_goal_says_nothing() {
    let (goals, _) = tracker(None, true);
    assert_eq!(goals.fresh_thread(), None);
    assert_eq!(goals.take_carry(), None);
}

// Carrying a goal across an account switch (goals §6.2.2)

/// "re-creates it active only when it was active"
#[test]
fn a_carry_is_active_only_when_it_was() {
    let carry = codex_goal_carry(&goal(json!({ "tokenBudget": 50_000 })));
    assert_eq!(carry.objective, "Make the build green");
    assert_eq!(json!(carry.status), "active");
    assert_eq!(carry.token_budget, Some(Some(50_000)));
    for status in ["paused", "blocked", "budget-limited", "usage-limited"] {
        assert_eq!(json!(codex_goal_carry(&goal(json!({ "status": status }))).status), "paused", "{status}");
    }
}

/// "keeps no budget as no budget, and omits one it never knew"
#[test]
fn a_carry_keeps_no_budget() {
    assert_eq!(codex_goal_carry(&goal(json!({ "tokenBudget": null }))).token_budget, Some(None));
    let unknown: AgentGoal = serde_json::from_value(json!({ "objective": "X", "status": "active" })).unwrap();
    assert_eq!(codex_goal_carry(&unknown).token_budget, None);
}

// A response a notification overtook is discarded (goals §6.2.5)

/// "a response with no notification in between is observed"
#[test]
fn a_response_nothing_overtook_is_observed() {
    let (goals, _) = tracker(None, false);
    let sent_at = goals.notification_count();
    assert_eq!(change(goals.responded(Some(plain()), sent_at)), Some(AgentGoalChange::Set));
}

// The notifications become thread.goal.updated (goals §6.2.1)

fn updated(turn_id: Option<&str>, goal: Value) -> Value {
    json!({ "threadId": "thread-1", "turnId": turn_id, "goal": goal })
}

/// "thread/goal/updated carries the whole goal, its turn and the raw frame"
#[test]
fn goal_updated_carries_the_goal_turn_and_frame() {
    let events = notify(&normaliser(), "thread/goal/updated", &updated(Some("turn-1"), codex_goal(json!({ "tokensUsed": 10 }))));
    let [event] = events.as_slice() else { panic!("{} events", events.len()) };
    assert_eq!(event.body, RuntimeEventBody::ThreadGoalUpdated(update(Some(goal(json!({ "tokensUsed": 10 }))), AgentGoalChange::Set, None).unwrap()));
    assert!(payload(event).get("previous").is_none());
    assert_eq!(event.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(event.raw.as_ref().unwrap().method.as_deref(), Some("thread/goal/updated"));
}

/// "a goal set outside any turn carries no turn id"
#[test]
fn a_goal_outside_a_turn_has_no_turn_id() {
    let events = notify(&normaliser(), "thread/goal/updated", &updated(None, codex_goal(json!({}))));
    assert_eq!(events[0].turn_id, None);
}

/// "thread/goal/cleared with nothing tracked is nothing — fixture 07's post-resume frame"
#[test]
fn clearing_nothing_is_nothing() {
    assert!(notify(&normaliser(), "thread/goal/cleared", &json!({ "threadId": "thread-1" })).is_empty());
}

/// "an unreadable goal is a warning, never a silent drop"
#[test]
fn an_unreadable_goal_is_a_warning() {
    let events = notify(&normaliser(), "thread/goal/updated", &updated(None, codex_goal(json!({ "status": "someNewStatus" }))));
    assert_eq!(type_of(&events[0]), "runtime.warning");
}

/// "an unreadable goal still counts as the provider speaking: counted, and it closes the snapshot window"
#[test]
fn an_unreadable_goal_counts_as_speaking() {
    let goals = Rc::new(CodexGoalTracker::new(CodexGoalTrackerOptions { known: Some(plain()), ..Default::default() }));
    goals.expect_resume_snapshot();
    let normaliser = CodexNormaliser::new(CodexNormaliserOptions { goals: Some(goals.clone()), ..Default::default() });
    notify(&normaliser, "thread/goal/updated", &updated(None, codex_goal(json!({ "status": "someNewStatus" }))));
    assert_eq!(goals.responded(Some(goal(json!({ "status": "complete" }))), 0), None, "an earlier reply is stale");
    let paused = goal(json!({ "status": "paused" }));
    assert_eq!(change(goals.notified(Some(paused))), Some(AgentGoalChange::Paused), "the snapshot window is closed");
}
