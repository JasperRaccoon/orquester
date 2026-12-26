//! Port of apps/daemon/src/workflows/agent/classify.ts
//!
//! What a watched session's thread says about the block (spec §5.4, §5.5).
//!
//! Account failures are read STRUCTURALLY: `failure_reason_of_activity` reads the `reason` / `resetsAt` every adapter stamps on its
//! `runtime.error` / `runtime.warning` rows, with the documented legacy-prefix fallback only for a row that carries no `reason` at all.
//! Only rows written after the block's baseline count.
//!
//! Known gap (covered by `maxMinutes`): an OpenCode session whose provider answers a 429 by retrying silently reports nothing at all
//! (no row, no settled turn), so the block sees a turn that never ends. `maxMinutes` interrupts it and the block fails `timeout`.
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ActivityFailureReason, LatestTurnSummary, SETTLED_TURN_STATES, ThreadItem, ThreadSnapshotPayload, TurnState,
};
use orq_chat_client_1::chat_client::TurnBaseline;
use rt::date::Date;
use serde::{Serialize, Serializer};
use serde_json::Value;

/// Where a block started watching a session: persisted with the command it precedes (§5.8). Read a persisted one with
/// [`parse_baseline`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBaseline {
    /// `turn_baseline(summary)`: the chat-client's turn baseline.
    #[serde(serialize_with = "serialize_turn")]
    pub turn: TurnBaseline,
    /// The newest item of the thread when the baseline was taken; rows after it are the block's.
    pub last_item_id: Option<String>,
    /// Wall-clock ISO time the baseline was taken (the fallback cut when `last_item_id` left the window).
    pub at: String,
    /// The thread's session status then: an `error` already there is not this block's failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_status: Option<String>,
}

/// `errored` is written only when true: nothing reads it back ([`parse_baseline`] drops it).
fn serialize_turn<S: Serializer>(turn: &TurnBaseline, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Turn<'a> {
        turn_id: Option<&'a str>,
        completed_at: Option<&'a str>,
        running: bool,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        errored: bool,
    }
    Turn { turn_id: turn.turn_id.as_deref(), completed_at: turn.completed_at.as_deref(), running: turn.running, errored: turn.errored }
        .serialize(serializer)
}

/// The baseline of a session as its summary and thread read at `now`. The snapshot is AHEAD of the summary, so its latest turn wins.
pub fn take_baseline(summary: Option<&SessionSummary>, snap: Option<&ThreadSnapshotPayload>, now: Date) -> AgentBaseline {
    todo!()
}

/// Parses a persisted baseline; `None` when it does not read.
pub fn parse_baseline(value: &Value) -> Option<AgentBaseline> {
    todo!()
}

/// The thread's rows written after the baseline: everything after `last_item_id` in list (log) order; when that row left the retained
/// window, the rows created after the baseline's time. The rows are shared, not copied.
pub fn items_after_baseline(items: &[ThreadItem], baseline: &AgentBaseline) -> Vec<ThreadItem> {
    todo!()
}

/// The newest account failure (usage limit / auth) the thread reports after the baseline.
pub fn failure_after_baseline(snap: &ThreadSnapshotPayload, baseline: &AgentBaseline) -> Option<ActivityFailureReason> {
    todo!()
}

/// The latest turn is not the one the baseline saw: another turn, or (when the baseline saw a turn running) that same turn, now
/// settled.
pub fn is_new_turn(latest: Option<&LatestTurnSummary>, baseline: &TurnBaseline) -> bool {
    latest.is_some_and(|latest| latest.turn_id != baseline.turn_id || (baseline.running && latest.completed_at != baseline.completed_at))
}

/// A turn in this state is over; no turn is not. TS takes the turn: a summary's `LatestTurnSummary` or a snapshot's `Turn`.
pub fn is_settled(latest: Option<TurnState>) -> bool {
    latest.is_some_and(|state| SETTLED_TURN_STATES.contains(&state))
}

/// The host's own words for a failed turn / errored session: `lastError`, the turn's error, the newest error row.
pub fn agent_error_message(snap: Option<&ThreadSnapshotPayload>, baseline: &AgentBaseline) -> String {
    todo!()
}

/// A one-line description of what the parent is doing now, for the run view (`activity`): its newest assistant text or meaningful
/// activity row, else its turn's state.
pub fn activity_line(snap: &ThreadSnapshotPayload) -> Option<String> {
    todo!()
}
