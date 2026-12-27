//! Port of packages/api/src/agent-chat/turn-state.ts
//!
//! The turn state machine (spec §5.1, §6.4), from T3 Code (MIT): `apps/server/src/orchestration/projector.ts:101-115`
//! (`settledTurnStateForSessionStatus`) and `:808-868` (the `thread.session-set` fold that drives `latestTurn`).

use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadSessionStatus, Turn, TurnState};
use std::borrow::Cow;

/// A turn in one of the four terminal states of `RuntimeTurnState`.
pub const fn is_settled_turn_state(state: TurnState) -> bool {
    state.is_settled()
}

/// A turn is settled **by session status**, not by `turn.completed` (§5.1): leaving `running` for `idle`/`ready` settles it
/// `completed`, for `stopped` `interrupted`, for `error` `failed`. `starting` and `running` leave it unsettled, which is what
/// keeps a late checkpoint or diff from extending the recorded duration.
pub const fn settled_turn_state_for_session_status(status: ThreadSessionStatus) -> Option<TurnState> {
    match status {
        ThreadSessionStatus::Idle | ThreadSessionStatus::Ready => Some(TurnState::Completed),
        ThreadSessionStatus::Stopped => Some(TurnState::Interrupted),
        ThreadSessionStatus::Error => Some(TurnState::Failed),
        ThreadSessionStatus::Starting | ThreadSessionStatus::Running | ThreadSessionStatus::Unknown(_) => None,
    }
}

/// Advance a turn row on a session transition, applying [`settled_turn_state_for_session_status`] and stamping `completed_at`
/// exactly once. `Cow::Borrowed` is TS's "same reference": nothing moved.
///
/// Only an UNSETTLED turn moves. A settled turn is final: a late checkpoint, diff or session bounce must never extend its
/// recorded duration (§5.1).
pub fn apply_session_status_to_turn<'a>(turn: &'a Turn, status: ThreadSessionStatus, at: &str) -> Cow<'a, Turn> {
    if is_settled_turn_state(turn.state) {
        return Cow::Borrowed(turn);
    }
    let Some(settled) = settled_turn_state_for_session_status(status) else {
        return Cow::Borrowed(turn);
    };
    // The session leaving "running" is the authoritative turn end; a running turn's `completed_at` can only hold a mid-turn
    // placeholder-checkpoint timestamp, so it is overwritten rather than preserved.
    Cow::Owned(Turn { state: settled, completed_at: Some(at.to_owned()), ..turn.clone() })
}

#[cfg(test)]
#[path = "turn_state_test.rs"]
mod turn_state_test;
