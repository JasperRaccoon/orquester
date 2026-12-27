//! Port of packages/api/src/agent-chat/turns.test.ts.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::TurnState;

const AT: &str = "2026-01-01T00:00:00.000Z";

fn turn(turn_id: Option<&str>) -> Turn {
    let state = if turn_id.is_none() { TurnState::Pending } else { TurnState::Completed };
    Turn { started_at: turn_id.map(|_| AT.to_owned()), ..Turn::new(turn_id.map(str::to_owned), state, AT) }
}

/// a duplicate id counts once, so later ordinals stay aligned
#[test]
fn a_duplicate_id_counts_once() {
    let turns = [turn(Some("a")), turn(Some("b")), turn(Some("b")), turn(Some("c"))];
    assert_eq!(started_turns(&turns).iter().map(|entry| entry.turn_id).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(turn_ordinal(&turns, "c"), Some(3));
}

/// turnOrdinal is 1-based and null for a pending or unknown turn
#[test]
fn turn_ordinal_is_1_based() {
    let turns = [turn(Some("a")), turn(None), turn(Some("b"))];
    assert_eq!(turn_ordinal(&turns, "a"), Some(1));
    assert_eq!(turn_ordinal(&turns, "b"), Some(2));
    assert_eq!(turn_ordinal(&turns, "zzz"), None);
}
