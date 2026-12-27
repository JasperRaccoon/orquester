//! Port of packages/api/src/agent-chat/goal.test.ts
//!
//! Every parser here reads a provider- or disk-shaped value, so each is tested against what it must refuse as much as
//! against what it keeps. It sits in this crate, not beside `goal.rs`, because it covers `parse_goal_support` too.
//!
//! The parsers take a JSON `Value`, so TS's `undefined`, `NaN` and infinities are the `null` or absent key JSON makes of
//! them, and its function, symbol, bigint and `Date` inputs have no counterpart.
use super::adapter_types::parse_goal_support;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::*;
use rt::json::to_value;
use serde::Serialize;
use serde_json::{Value, json};

const STATUSES: [&str; 7] = ["active", "paused", "blocked", "budget-limited", "usage-limited", "complete", "failed"];
const CHANGES: [&str; 12] =
    ["set", "replaced", "restored", "progress", "checked", "paused", "resumed", "blocked", "limited", "achieved", "failed", "cleared"];

fn full() -> Value {
    json!({
        "objective": "Make CI green",
        "status": "active",
        "goalId": "goal-1",
        "phase": "verifying",
        "rounds": 2,
        "lastCheck": "lint still fails",
        "tokensUsed": 12_345,
        "tokenBudget": 200_000,
        "elapsedMs": 90_000,
        "setAt": "2026-09-24T10:00:00.000Z"
    })
}

fn goal(objective: &str) -> AgentGoal {
    AgentGoal::new(objective, AgentGoalStatus::Active)
}

/// `{ ...base, ...extra }`.
fn with(base: &Value, extra: Value) -> Value {
    let mut merged = base.as_object().unwrap().clone();
    rt::json::spread(&mut merged, &extra);
    Value::Object(merged)
}

fn without(base: &Value, key: &str) -> Value {
    let mut rest = base.as_object().unwrap().clone();
    rt::json::delete(&mut rest, key);
    Value::Object(rest)
}

/// The parsed value as the object TS would hold; `None` when the parser refused.
fn read<T: Serialize>(parsed: Option<T>) -> Option<Value> {
    parsed.map(|parsed| to_value(&parsed))
}

// --- parseAgentGoal ---

/// an objective and a status are all a goal needs
#[test]
fn an_objective_and_a_status_are_all_a_goal_needs() {
    for status in STATUSES {
        let value = json!({ "objective": "x", "status": status });
        assert_eq!(read(parse_agent_goal(&value)), Some(value));
    }
}

/// a goal without a usable objective or status is no goal
#[test]
fn a_goal_without_a_usable_objective_or_status_is_no_goal() {
    for (label, value) in [
        ("no objective", json!({ "status": "active" })),
        ("an empty objective", json!({ "objective": "", "status": "active" })),
        ("a numeric objective", json!({ "objective": 5, "status": "active" })),
        ("a null objective", json!({ "objective": null, "status": "active" })),
        ("no status", json!({ "objective": "x" })),
        ("an unknown status", json!({ "objective": "x", "status": "done" })),
        ("a provider's own spelling", json!({ "objective": "x", "status": "budgetLimited" })),
        ("a status in another case", json!({ "objective": "x", "status": "Active" })),
        ("a numeric status", json!({ "objective": "x", "status": 1 })),
    ] {
        assert_eq!(parse_agent_goal(&value), None, "{label}");
    }
}

/// anything that is not a record is no goal, and nothing makes the parser throw
#[test]
fn anything_that_is_not_a_record_is_no_goal() {
    for value in [json!(null), json!("goal"), json!(5), json!(true), json!([]), json!([full()]), json!({})] {
        assert_eq!(parse_agent_goal(&value), None, "expected None for {value}");
    }
}

/// an optional field of the wrong type or range is dropped, and the goal kept
#[test]
fn an_optional_field_of_the_wrong_type_or_range_is_dropped() {
    let minimal = json!({ "objective": "x", "status": "active" });
    for (label, extra) in [
        ("a numeric goalId", json!({ "goalId": 5 })),
        ("an empty goalId", json!({ "goalId": "" })),
        ("an empty phase", json!({ "phase": "" })),
        ("a negative round count", json!({ "rounds": -1 })),
        ("a NaN round count", json!({ "rounds": f64::NAN })),
        ("an infinite round count", json!({ "rounds": f64::INFINITY })),
        ("a round count spelled as a string", json!({ "rounds": "3" })),
        ("a lastCheck that is a record", json!({ "lastCheck": { "reason": "x" } })),
        ("an empty lastCheck", json!({ "lastCheck": "" })),
        ("negative tokens", json!({ "tokensUsed": -5 })),
        ("a negative budget", json!({ "tokenBudget": -1 })),
        ("a budget spelled as a string", json!({ "tokenBudget": "100" })),
        ("a NaN elapsed time", json!({ "elapsedMs": f64::NAN })),
        ("a numeric setAt", json!({ "setAt": 0 })),
        ("an empty setAt", json!({ "setAt": "" })),
    ] {
        assert_eq!(read(parse_agent_goal(&with(&minimal, extra))).as_ref(), Some(&minimal), "{label}");
    }
}

/// a null token budget is kept — the goal has none — and zero is a count, not a gap
#[test]
fn a_null_token_budget_is_kept_and_zero_is_a_count() {
    for value in [
        json!({ "objective": "x", "status": "active", "tokenBudget": null }),
        json!({ "objective": "x", "status": "active", "rounds": 0, "tokensUsed": 0, "tokenBudget": 0, "elapsedMs": 0 }),
    ] {
        assert_eq!(read(parse_agent_goal(&value)), Some(value));
    }
}

/// unknown keys are dropped, a thread goal's updatedAt included
#[test]
fn unknown_keys_are_dropped_a_thread_goals_updated_at_included() {
    let value = with(&full(), json!({ "updatedAt": "2026-09-24T11:00:00.000Z", "extra": { "a": 1 } }));
    let parsed = read(parse_agent_goal(&value)).unwrap();
    assert_eq!(parsed, full());
    assert!(parsed.get("updatedAt").is_none());
}

// --- parseGoalUpdatedPayload ---

/// a payload with a goal, a change and the previous goal parses
#[test]
fn a_payload_with_a_goal_a_change_and_the_previous_goal_parses() {
    let payload = GoalUpdatedPayload {
        goal: Some(AgentGoal { rounds: Some(1.0), ..goal("Ship it") }),
        change: AgentGoalChange::Replaced,
        previous: Some(goal("Old aim")),
    };
    assert_eq!(parse_goal_updated_payload(&to_value(&payload)), Some(payload));
}

/// a null goal is the thread having none any more
#[test]
fn a_null_goal_is_the_thread_having_none_any_more() {
    let payload = GoalUpdatedPayload { goal: None, change: AgentGoalChange::Cleared, previous: Some(goal("Ship it")) };
    assert_eq!(parse_goal_updated_payload(&to_value(&payload)), Some(payload));
    let bare = json!({ "goal": null, "change": "cleared" });
    assert_eq!(read(parse_goal_updated_payload(&bare)), Some(bare));
}

/// a goal that does not parse, or no goal field at all, is no payload
#[test]
fn a_goal_that_does_not_parse_or_no_goal_field_is_no_payload() {
    for value in [
        json!({ "goal": { "objective": "", "status": "active" }, "change": "set" }),
        json!({ "goal": "Ship it", "change": "set" }),
        json!({ "change": "set" }),
    ] {
        assert_eq!(parse_goal_updated_payload(&value), None, "{value}");
    }
}

/// an unknown or missing change is no payload
#[test]
fn an_unknown_or_missing_change_is_no_payload() {
    for change in [json!("done"), json!("Set"), json!(""), json!(3), json!(null)] {
        assert_eq!(parse_goal_updated_payload(&json!({ "goal": goal("x"), "change": change })), None, "change {change}");
    }
    assert_eq!(parse_goal_updated_payload(&json!({ "goal": goal("x") })), None, "no change");
    for change in CHANGES {
        assert!(parse_goal_updated_payload(&json!({ "goal": goal("x"), "change": change })).is_some(), "{change}");
    }
}

/// a previous goal that does not parse is dropped, and the payload kept
#[test]
fn a_previous_goal_that_does_not_parse_is_dropped_and_the_payload_kept() {
    for previous in [json!(null), json!({ "status": "complete" }), json!("Ship it"), json!(7)] {
        assert_eq!(
            read(parse_goal_updated_payload(&json!({ "goal": null, "change": "achieved", "previous": previous }))),
            Some(json!({ "goal": null, "change": "achieved" })),
            "previous {previous}"
        );
    }
}

/// unknown keys are dropped at every level of the payload
#[test]
fn unknown_keys_are_dropped_at_every_level_of_the_payload() {
    let value = json!({
        "goal": with(&to_value(&goal("x")), json!({ "extra": 1 })),
        "change": "set",
        "previous": with(&to_value(&goal("y")), json!({ "extra": 2 })),
        "turnId": "t-1"
    });
    assert_eq!(
        read(parse_goal_updated_payload(&value)),
        Some(json!({ "goal": goal("x"), "change": "set", "previous": goal("y") }))
    );
}

/// anything that is not a record is no payload
#[test]
fn anything_that_is_not_a_record_is_no_payload() {
    for value in [json!(null), json!("goal.updated"), json!(1), json!([]), json!(true)] {
        assert_eq!(parse_goal_updated_payload(&value), None, "{value}");
    }
}

// --- goalActivitySummary (§4.3) ---

/// a truncated goal summary never splits a surrogate pair
#[test]
fn a_truncated_goal_summary_never_splits_a_surrogate_pair() {
    let emoji = goal_activity_summary(&GoalUpdatedPayload {
        goal: Some(goal(&"🙂".repeat(150))),
        change: AgentGoalChange::Set,
        previous: None,
    });
    assert!(emoji.ends_with('…'));
    // Half a pair reads as U+FFFD in a Rust string.
    assert!(!emoji.contains('\u{fffd}'), "no lone high surrogate");
}

// --- the predicates ---

/// only a progress row is hidden
#[test]
fn only_a_progress_row_is_hidden() {
    for change in CHANGES {
        assert_eq!(is_hidden_goal_change(AgentGoalChange::from_name(change).unwrap()), change == "progress", "{change}");
    }
}

/// a goal is unfinished until it is complete or failed
#[test]
fn a_goal_is_unfinished_until_it_is_complete_or_failed() {
    assert!(!is_unfinished_goal(None));
    for status in STATUSES {
        let goal = AgentGoal::new("x", AgentGoalStatus::from_name(status).unwrap());
        assert_eq!(is_unfinished_goal(Some(&goal)), !["complete", "failed"].contains(&status), "{status}");
    }
}

/// sameGoalState compares objective, status, rounds, phase and last check — nothing else
#[test]
fn same_goal_state_compares_objective_status_rounds_phase_and_last_check() {
    let base = AgentGoal { rounds: Some(1.0), phase: Some("planning".into()), last_check: Some("not yet".into()), ..goal("x") };
    let counted = AgentGoal {
        goal_id: Some("g".into()),
        tokens_used: Some(99.0),
        token_budget: Some(None),
        elapsed_ms: Some(5.0),
        set_at: Some("2026-09-24T10:00:00.000Z".into()),
        ..base.clone()
    };
    assert!(same_goal_state(Some(&base), Some(&counted)), "counters and ids are not state");
    for (field, moved) in [
        ("objective", AgentGoal { objective: "y".into(), ..base.clone() }),
        ("status", AgentGoal { status: AgentGoalStatus::Paused, ..base.clone() }),
        ("rounds", AgentGoal { rounds: Some(2.0), ..base.clone() }),
        ("phase", AgentGoal { phase: Some("executing".into()), ..base.clone() }),
        ("lastCheck", AgentGoal { last_check: Some("still not".into()), ..base.clone() }),
        ("a count that appears is a change", AgentGoal { rounds: None, ..base.clone() }),
    ] {
        assert!(!same_goal_state(Some(&base), Some(&moved)), "{field}");
    }
}

/// sameGoalState reads no goal as no goal, whichever way it is spelled
#[test]
fn same_goal_state_reads_no_goal_as_no_goal() {
    assert!(same_goal_state(None, None));
    assert!(!same_goal_state(None, Some(&goal("x"))));
    assert!(!same_goal_state(Some(&goal("x")), None));
}

// --- parseThreadGoal ---

/// a thread goal is a goal plus the string updatedAt of the row that produced it
#[test]
fn a_thread_goal_is_a_goal_plus_the_string_updated_at_of_its_row() {
    for stored in [
        with(&full(), json!({ "updatedAt": "2026-09-24T11:00:00.000Z" })),
        json!({ "objective": "x", "status": "failed", "updatedAt": "" }),
    ] {
        assert_eq!(read(parse_thread_goal(&stored)), Some(stored));
    }
}

/// a thread goal without a string updatedAt, or whose goal does not parse, is none
#[test]
fn a_thread_goal_without_a_string_updated_at_or_whose_goal_does_not_parse_is_none() {
    assert_eq!(parse_thread_goal(&full()), None, "no updatedAt");
    assert_eq!(parse_thread_goal(&with(&full(), json!({ "updatedAt": 5 }))), None);
    assert_eq!(parse_thread_goal(&with(&full(), json!({ "status": "done", "updatedAt": "2026-09-24T11:00:00.000Z" }))), None);
    for value in [json!(null), json!("goal"), json!([])] {
        assert_eq!(parse_thread_goal(&value), None, "{value}");
    }
}

// --- The typed command (§5.1) and the capability block (§4.5) ---

/// isGoalCommandText is `/goal` then whitespace or nothing, in any case, after trimming
#[test]
fn is_goal_command_text_is_goal_then_whitespace_or_nothing() {
    for text in ["/goal", "/goal pause", "  /GOAL clear  ", "/Goal Make CI green", "/goal\nfix it", "/goal\tstatus"] {
        assert!(is_goal_command_text(text), "{text:?}");
    }
    for text in ["/goals", "/goalie", "goal pause", "fix it /goal x", "//goal", "", "   "] {
        assert!(!is_goal_command_text(text), "{text:?}");
    }
}

/// parseGoalSupport keeps a well-formed block and only the actions this build knows
#[test]
fn parse_goal_support_keeps_a_well_formed_block_and_only_the_known_actions() {
    let block = json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true });
    assert_eq!(read(parse_goal_support(&block)), Some(block));
    assert_eq!(
        read(parse_goal_support(&json!({
            "command": "provider", "actions": ["clear", "teleport", "continue", 7], "continuesAcrossTurns": false, "extra": 1
        }))),
        Some(json!({ "command": "provider", "actions": ["continue", "clear"], "continuesAcrossTurns": false })),
        "an unknown action is dropped, not the block; the order is the spec's; unknown keys go"
    );
}

/// parseGoalSupport reads a block that does not parse as none
#[test]
fn parse_goal_support_reads_a_block_that_does_not_parse_as_none() {
    let good = json!({ "command": "host", "actions": [], "continuesAcrossTurns": true });
    assert!(parse_goal_support(&good).is_some());
    for value in [
        json!(null),
        json!("host"),
        json!([good]),
        with(&good, json!({ "command": "server" })),
        without(&good, "command"),
        with(&good, json!({ "actions": "pause" })),
        with(&good, json!({ "continuesAcrossTurns": "yes" })),
        json!({ "command": "host", "actions": [] }),
    ] {
        assert_eq!(parse_goal_support(&value), None, "{value}");
    }
}
