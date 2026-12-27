//! Port of packages/api/src/agent-chat/turn-state.test.ts (from T3 Code (MIT):
//! `apps/server/src/orchestration/projector.ts:101-115`).
use super::*;

fn turn(turn_id: Option<&str>, state: TurnState) -> Turn {
    Turn {
        started_at: Some("2026-01-01T00:00:01.000Z".into()),
        ..Turn::new(turn_id.map(str::to_owned), state, "2026-01-01T00:00:00.000Z")
    }
}

/// a settled turn never moves again: a late transition cannot extend it
#[test]
fn a_settled_turn_never_moves_again() {
    let original = Turn { completed_at: Some("2026-01-01T00:00:05.000Z".into()), ..turn(Some("t1"), TurnState::Interrupted) };
    let next = apply_session_status_to_turn(&original, ThreadSessionStatus::Ready, "2026-01-01T00:01:00.000Z");
    assert_eq!(next.state, TurnState::Interrupted);
    assert_eq!(next.completed_at.as_deref(), Some("2026-01-01T00:00:05.000Z"));
}

/// a pending turn (no turn id yet) settles too
#[test]
fn a_pending_turn_settles_too() {
    let pending = Turn { started_at: None, ..turn(None, TurnState::Pending) };
    let settled = apply_session_status_to_turn(&pending, ThreadSessionStatus::Error, "2026-01-01T00:00:09.000Z");
    assert_eq!(settled.state, TurnState::Failed);
}
