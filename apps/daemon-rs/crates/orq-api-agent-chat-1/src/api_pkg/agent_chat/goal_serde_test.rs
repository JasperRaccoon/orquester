//! What the port adds to goal.ts: serde reads a goal by the parsers' rule, and the row texts of §4.3.
use super::*;
use serde_json::json;

/// An odd optional field costs that field, not the goal around it.
#[test]
fn serde_drops_an_odd_optional_field_and_keeps_the_goal() {
    let odd = json!({
        "objective": "x", "status": "active", "goalId": 5, "phase": "", "rounds": "3", "lastCheck": null, "tokensUsed": -5,
        "tokenBudget": null, "elapsedMs": 1.5, "setAt": 0, "updatedAt": "t", "extra": 1
    });
    let kept = AgentGoal { token_budget: Some(None), elapsed_ms: Some(1.5), ..AgentGoal::new("x", AgentGoalStatus::Active) };
    assert_eq!(rt::json::from_value::<AgentGoal>(odd.clone()).unwrap(), kept);
    assert_eq!(
        rt::json::from_value::<ThreadGoal>(odd.clone()).unwrap(),
        ThreadGoal { goal: kept.clone(), updated_at: "t".to_owned() }
    );
    assert_eq!(
        rt::json::from_value::<GoalUpdatedPayload>(json!({ "goal": odd, "change": "set", "previous": { "status": "active" } })).unwrap(),
        GoalUpdatedPayload { goal: Some(kept), change: AgentGoalChange::Set, previous: None }
    );
}

/// What the parsers call no goal, serde refuses.
#[test]
fn serde_refuses_what_the_parsers_refuse() {
    assert!(rt::json::from_value::<AgentGoal>(json!({ "objective": "", "status": "active" })).is_err());
    assert!(rt::json::from_value::<ThreadGoal>(json!({ "objective": "x", "status": "active" })).is_err());
    assert!(rt::json::from_value::<GoalUpdatedPayload>(json!({ "change": "set" })).is_err());
}

#[test]
fn a_row_reads_the_goal_it_names() {
    let goal = |status, rounds: Option<f64>, last_check: Option<&str>| {
        Some(AgentGoal { rounds, last_check: last_check.map(str::to_owned), ..AgentGoal::new("Ship it", status) })
    };
    let active = || goal(AgentGoalStatus::Active, None, None);
    let checked = || goal(AgentGoalStatus::Active, Some(2.0), Some("lint fails"));
    for (change, goal, previous, text) in [
        (AgentGoalChange::Set, active(), None, "Goal set: Ship it"),
        (AgentGoalChange::Set, None, None, "Goal set"),
        (AgentGoalChange::Checked, checked(), None, "Goal check 2: not met \u{2014} lint fails"),
        (AgentGoalChange::Checked, active(), None, "Goal check: not met"),
        (AgentGoalChange::Blocked, checked(), None, "Goal blocked: lint fails"),
        (AgentGoalChange::Limited, goal(AgentGoalStatus::UsageLimited, None, None), None, "Goal stopped: usage limit reached"),
        (AgentGoalChange::Limited, active(), None, "Goal stopped: token budget reached"),
        (AgentGoalChange::Achieved, None, active(), "Goal achieved: Ship it"),
        (AgentGoalChange::Failed, None, checked(), "Goal can't be met: lint fails"),
        // A cleared row names the goal that ended, never the current one.
        (AgentGoalChange::Cleared, active(), None, "Goal cleared"),
        (AgentGoalChange::Cleared, None, active(), "Goal cleared: Ship it"),
    ] {
        assert_eq!(goal_activity_summary(&GoalUpdatedPayload { goal, change, previous }), text);
    }
    let long = AgentGoal::new(format!("{} tail", "a".repeat(198)), AgentGoalStatus::Active);
    assert_eq!(
        goal_activity_summary(&GoalUpdatedPayload { goal: Some(long), change: AgentGoalChange::Set, previous: None }),
        format!("Goal set: {}\u{2026}", "a".repeat(198))
    );
}
