//! Port of packages/api/src/agent-chat/interaction-mode.test.ts
use super::super::thread::{ThreadMessageItem, TurnState};
use super::*;
use InteractionMode::{Default, Plan};
use TurnState::{Completed, Running};

fn turn(turn_id: &str, state: TurnState, interaction_mode: Option<InteractionMode>) -> Turn {
    Turn { started_at: Some("t".into()), interaction_mode, ..Turn::new(Some(turn_id.into()), state, "t") }
}

fn user(id: &str, turn_id: &str, interaction_mode: Option<InteractionMode>) -> ThreadItem {
    ThreadMessageItem {
        turn_id: Some(turn_id.into()),
        interaction_mode,
        ..ThreadMessageItem::new(id, ThreadMessageRole::User, "x", "t")
    }
    .into()
}

/// the running turn's mode, else the latest unsettled, else the latest; default when none
#[test]
fn the_running_turns_mode_else_the_latest() {
    assert_eq!(current_interaction_mode(None, &[], &[]), Default);
    let turns = [turn("t1", Completed, Some(Default)), turn("t2", Running, Some(Plan))];
    assert_eq!(current_interaction_mode(Some("t2"), &turns, &[]), Plan);
    assert_eq!(
        current_interaction_mode(None, &[turn("t1", Completed, Some(Plan))], &[]),
        Plan,
        "an idle thread keeps its latest turn's mode"
    );
}

/// a steer that switched the running turn's mode is the latest word (T6-M2)
#[test]
fn a_steer_that_switched_the_running_turns_mode_is_the_latest_word() {
    let turns = [turn("t1", Running, Some(Default))];
    let mut items = vec![user("u1", "t1", None), user("u2", "t1", Some(Plan))];
    assert_eq!(current_interaction_mode(Some("t1"), &turns, &items), Plan);
    // And back again.
    items.push(user("u3", "t1", Some(Default)));
    assert_eq!(current_interaction_mode(Some("t1"), &turns, &items), Default);
    // A message of another turn says nothing about this one.
    assert_eq!(current_interaction_mode(Some("t1"), &turns, &[user("u9", "t0", Some(Plan))]), Default);
}

/// a turn that recorded no mode reads as the latest earlier turn that did
#[test]
fn a_turn_that_recorded_no_mode_reads_as_the_latest_earlier_turn_that_did() {
    let none = Turn { completed_at: Some("t".into()), ..turn("t2", Completed, None) };
    assert_eq!(current_interaction_mode(None, &[turn("t1", Completed, Some(Plan)), none.clone()], &[]), Plan);
    assert_eq!(current_interaction_mode(None, &[none], &[]), Default);
}
