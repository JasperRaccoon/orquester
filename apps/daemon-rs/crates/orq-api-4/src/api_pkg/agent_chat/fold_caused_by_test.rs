//! Port of packages/api/src/agent-chat/fold.caused-by.test.ts
//!
//! `causedBy` on the turn-start event (unified MCP design 2026-10-15 §8.4): folded onto `Turn::caused_by`, kept by the turn-only
//! reducer and the snapshot cache, tolerant of older logs (no field) and of a value that does not parse.
use super::fold_snapshot::{deserialize_fold_state, serialize_fold_state};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{CausedBy, ThreadSessionStatus, TurnState};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::DomainEvent;
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{apply_turn_event, fold_thread};
use orq_api_agent_chat_9::api_pkg::agent_chat::test_helpers::{created, reset, session_set, turn_start};
use serde_json::{Value, json};
use std::rc::Rc;

fn exchange() -> CausedBy {
    CausedBy { thread_id: "requester".into(), exchange_id: "ex-1".into(), hop: 3, origin: rt::Origin::new() }
}

fn log(caused_by: Option<Value>) -> Vec<DomainEvent> {
    reset();
    let created = created();
    let mut start = rt::json::to_value(&turn_start("u1"));
    if let Some(caused_by) = caused_by {
        start["payload"]["causedBy"] = caused_by;
    }
    vec![
        created,
        rt::json::from_value(start).unwrap(),
        session_set(ThreadSessionStatus::Running, Some("T-1")),
        session_set(ThreadSessionStatus::Ready, None),
    ]
}

/// an agent-caused turn keeps its causedBy through the fold, the turn reducer and the snapshot cache
#[test]
fn an_agent_caused_turn_keeps_its_caused_by_through_the_fold_the_turn_reducer_and_the_snapshot_cache() {
    let events = log(Some(json!({ "threadId": "requester", "exchangeId": "ex-1", "hop": 3 })));
    let state = fold_thread(&events);
    assert_eq!(state.turns[0].caused_by, Some(exchange()));
    assert_eq!(state.turns[0].state, TurnState::Completed, "settling the turn keeps the field");

    let turns = events.iter().fold(Rc::default(), |turns, event| apply_turn_event(&turns, event));
    assert_eq!(turns[0].caused_by, Some(exchange()));

    let restored = deserialize_fold_state(rt::json::parse(&rt::json::stringify(&serialize_fold_state(&state))).unwrap()).unwrap();
    assert_eq!(restored.turns[0].caused_by, Some(exchange()));
}

/// a user-authored turn and every turn of an older log carry no causedBy
#[test]
fn a_user_authored_turn_and_every_turn_of_an_older_log_carry_no_caused_by() {
    let state = fold_thread(log(None));
    assert_eq!(state.turns.len(), 1);
    assert_eq!(state.turns[0].caused_by, None);
}

/// a causedBy that does not parse is no exchange, and the turn still folds
#[test]
fn a_caused_by_that_does_not_parse_is_no_exchange_and_the_turn_still_folds() {
    for bad in [
        json!({ "threadId": "", "exchangeId": "x", "hop": 1 }),
        json!({ "threadId": "a", "exchangeId": "x", "hop": 0 }),
        json!("ex-1"),
        json!(null),
    ] {
        let state = fold_thread(log(Some(bad.clone())));
        assert_eq!(state.turns.len(), 1);
        assert_eq!(state.turns[0].caused_by, None, "{bad}");
    }
}
