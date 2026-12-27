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
    ActivityFailureReason, LatestTurnSummary, SETTLED_TURN_STATES, ThreadItem, ThreadMessageRole, ThreadSessionStatus, ThreadSnapshotPayload,
    TurnState, failure_reason_of_activity,
};
use orq_chat_client_1::chat_client::{TurnBaseline, turn_baseline};
use rt::date::{self, Date};
use rt::{json, str16};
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

/// A summary's turn baseline is written whole, `errored: false` included; a snapshot's and a parsed one have no `errored`.
fn serialize_turn<S: Serializer>(turn: &TurnBaseline, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Turn<'a> {
        turn_id: Option<&'a str>,
        completed_at: Option<&'a str>,
        running: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        errored: Option<bool>,
    }
    Turn { turn_id: turn.turn_id.as_deref(), completed_at: turn.completed_at.as_deref(), running: turn.running, errored: turn.errored }
        .serialize(serializer)
}

/// The baseline of a session as its summary and thread read at `now`. The snapshot is AHEAD of the summary, so its latest turn wins.
pub fn take_baseline(summary: Option<&SessionSummary>, snap: Option<&ThreadSnapshotPayload>, now: Date) -> AgentBaseline {
    let mut turn = summary.map(turn_baseline).unwrap_or_default();
    // The snapshot is AHEAD of the summary (the summary rides a host poll): a summary still showing a settled turn as running would
    // otherwise make that turn's settling look like a new turn of ours.
    if let Some((snap, last)) = snap.and_then(|snap| Some((snap, snap.turns.last()?))) {
        turn = TurnBaseline {
            turn_id: last.turn_id.clone(),
            completed_at: last.completed_at.clone(),
            running: matches!(last.state, TurnState::Running | TurnState::Pending)
                || matches!(snap.head.session.status, ThreadSessionStatus::Running | ThreadSessionStatus::Starting),
            errored: None,
        };
    }
    let session_status = snap.map(|snap| snap.head.session.status).or_else(|| summary?.chat_session_status);
    AgentBaseline {
        turn,
        last_item_id: snap.and_then(|snap| snap.items.last()).map(|item| item.id().to_owned()),
        at: now.to_iso_string().unwrap_or_default(),
        session_status: session_status.map(|status| status.as_str().to_owned()),
    }
}

/// Parses a persisted baseline; `None` when it does not read.
pub fn parse_baseline(value: &Value) -> Option<AgentBaseline> {
    let turn = value.get("turn").filter(|turn| turn.is_object() || turn.is_array())?;
    let text = |value: &Value, key: &str| json::get_str(value, &[key]).map(str::to_owned);
    Some(AgentBaseline {
        at: text(value, "at")?,
        turn: TurnBaseline {
            turn_id: text(turn, "turnId"),
            completed_at: text(turn, "completedAt"),
            running: json::get_bool(turn, &["running"]) == Some(true),
            errored: None,
        },
        last_item_id: text(value, "lastItemId"),
        session_status: text(value, "sessionStatus"),
    })
}

/// The thread's rows written after the baseline: everything after `last_item_id` in list (log) order; when that row left the retained
/// window, the rows created after the baseline's time. The rows are shared, not copied.
pub fn items_after_baseline(items: &[ThreadItem], baseline: &AgentBaseline) -> Vec<ThreadItem> {
    let Some(last_item_id) = &baseline.last_item_id else { return items.to_vec() };
    if let Some(at) = items.iter().position(|item| item.id() == last_item_id) {
        return items[at + 1..].to_vec();
    }
    let cut = date::parse(&baseline.at);
    // An unreadable time (NaN) on either side is not after.
    items.iter().filter(|item| date::parse(item.created_at()) > cut).cloned().collect()
}

/// The newest account failure (usage limit / auth) the thread reports after the baseline.
pub fn failure_after_baseline(snap: &ThreadSnapshotPayload, baseline: &AgentBaseline) -> Option<ActivityFailureReason> {
    items_after_baseline(&snap.items, baseline).iter().rev().find_map(|item| failure_reason_of_activity(item.as_activity()?))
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
    if let Some(error) = snap.and_then(|snap| trimmed(snap.head.session.last_error.as_deref())) {
        return error.to_owned();
    }
    let turn = snap.and_then(|snap| snap.turns.last());
    if let Some(error) = turn.and_then(|turn| trimmed(turn.error_message.as_deref())) {
        return error.to_owned();
    }
    if let Some(snap) = snap {
        for item in items_after_baseline(&snap.items, baseline).iter().rev() {
            if let ThreadItem::Activity(item) = item
                && item.activity_kind == "runtime.error"
            {
                return trimmed(json::get_str(&item.payload, &["message"])).unwrap_or(&item.summary).to_owned();
            }
        }
    }
    if turn.is_some_and(|turn| turn.state == TurnState::Interrupted) {
        return "The agent's turn was interrupted.".into();
    }
    "The agent's turn failed.".into()
}

/// The activity rows that say what the agent DOES: its tool calls, the subagents it launches, the cards it raises, a compaction, a
/// proposed plan. Never `runtime.warning` / `runtime.error` (a provider's stderr, such as Codex's "Linux sandbox uses bubblewrap…", or
/// its own notices), a tool's raw `tool.output` chunk, or any other bookkeeping row.
const ACTIVITY_LINE_KINDS: &[&str] = &[
    "tool.started",
    "tool.updated",
    "tool.completed",
    "tool.denied",
    "task.started",
    "task.completed",
    "approval.requested",
    "user-input.requested",
    "context-compaction",
    "turn.proposed.completed",
];

/// A one-line description of what the parent is doing now, for the run view (`activity`): its newest assistant text or meaningful
/// activity row, else its turn's state.
pub fn activity_line(snap: &ThreadSnapshotPayload) -> Option<String> {
    for item in snap.items.iter().rev() {
        if json::non_empty(item.agent_id()).is_some() {
            continue;
        }
        match item {
            ThreadItem::Message(message) => {
                if message.role != ThreadMessageRole::Assistant {
                    continue;
                }
                if let Some(line) = message.text.split('\n').find_map(|line| trimmed(Some(line))) {
                    return Some(clip_line(line));
                }
            }
            ThreadItem::Activity(activity) => {
                if !ACTIVITY_LINE_KINDS.contains(&activity.activity_kind.as_str()) {
                    continue;
                }
                if let Some(summary) = trimmed(Some(&activity.summary)) {
                    return Some(clip_line(summary));
                }
            }
        }
    }
    let working = snap.turns.last().is_some_and(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending));
    working.then(|| "Working".into())
}

/// The text trimmed, unless absent or blank.
fn trimmed(text: Option<&str>) -> Option<&str> {
    json::non_empty(text.map(str16::trim))
}

fn clip_line(line: &str) -> String {
    if str16::len(line) > 160 { format!("{}…", str16::slice(line, 0, 157)) } else { line.to_owned() }
}

#[cfg(test)]
#[path = "classify_test.rs"]
mod classify_test;
