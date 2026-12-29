//! Port of apps/daemon/src/agent-host/ingestion/coalesce.ts
//!
//! `tool.updated` coalescing and the two snapshot-time drops.
//!
//! Coalescing: `item.updated` coalesces to the latest per stable tool-call id **within the same turn** inside a 50 ms window, capped at
//! 512 pending rows; a call with no stable id passes through unchanged (labels are not unique under parallel tool use), and any
//! non-update event closes the window immediately so ordering is preserved.
//!
//! Snapshot drops: a `tool.updated` row that a later `tool.completed` **in the same turn** supersedes is dropped outright, and so are all
//! but the newest `context-window.updated` per turn. Both matchings are per turn because a live `thread.reverted` makes the client discard
//! whole turns, and a completion in a different turn could vanish and leave the dropped update unrepresented.
//!
//! Rows are `Rc`: TS's "returned by reference" is the same `Rc` (or `Cow::Borrowed` for an event).
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, DomainEventBody, ThreadActivityAppendedPayload, ThreadActivityItem, slim_activity_payload,
};
use rt::json::record;
use rt::{re, str16};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The coalescing window.
pub const COALESCE_WINDOW_MS: i64 = 50;
/// Past this many pending rows the window is closed early.
pub const MAX_PENDING_UPDATES: usize = 512;

fn as_trimmed_string(value: Option<&Value>) -> Option<&str> {
    Some(str16::trim(value?.as_str()?)).filter(|trimmed| !trimmed.is_empty())
}

/// The stable tool-call identity a coalescing run keys on. Only a real id counts: labels are not unique when tools execute in parallel, so
/// an anonymous call must pass through rather than swallow its siblings. It takes the activity's payload.
pub fn stable_tool_call_id(payload: &Value) -> Option<&str> {
    let payload = record(Some(payload))?;
    let nested = record(payload.get("data"));
    as_trimmed_string(payload.get("toolUseId"))
        .or_else(|| as_trimmed_string(payload.get("toolCallId")))
        .or_else(|| as_trimmed_string(nested?.get("toolUseId")))
        .or_else(|| as_trimmed_string(nested?.get("toolCallId")))
}

fn coalesce_key(activity: &ThreadActivityItem, identity: &str) -> String {
    format!("{}\0{identity}", activity.turn_id.as_deref().unwrap_or(""))
}

/// Retain only the latest in-flight update for each stable tool-call id in one run. Anonymous calls pass through. Survivors stay in
/// arrival order.
pub fn coalesce_tool_updates(activities: &[Rc<ThreadActivityItem>]) -> Vec<Rc<ThreadActivityItem>> {
    let mut seen = HashSet::new();
    let mut latest = Vec::new();
    for activity in activities.iter().rev() {
        // An older row of a call already kept.
        if stable_tool_call_id(&activity.payload).is_some_and(|identity| !seen.insert(coalesce_key(activity, identity))) {
            continue;
        }
        latest.push(activity.clone());
    }
    latest.reverse();
    latest
}

// --- Snapshot-time drops ---

/// Matches the validity rule the client's context meter uses: rows without a finite, non-negative `usedTokens` are skipped during its
/// backward walk, so they must not shadow an earlier resolvable row here.
fn is_resolvable_context_window_activity(activity: &ThreadActivityItem) -> bool {
    activity.activity_kind == "context-window.updated"
        && record(Some(&activity.payload))
            .and_then(|payload| payload.get("usedTokens")?.as_f64())
            .is_some_and(|used_tokens| used_tokens.is_finite() && used_tokens >= 0.0)
}

/// Drop all but the last resolvable `context-window.updated` per turn: clients only read the latest usage value. Malformed rows pass
/// through untouched rather than shadowing a valid earlier row.
fn drop_stale_context_window_activities(activities: Vec<Rc<ThreadActivityItem>>) -> Vec<Rc<ThreadActivityItem>> {
    let mut latest_index_by_turn: HashMap<Option<String>, usize> = HashMap::new();
    for (index, activity) in activities.iter().enumerate() {
        if is_resolvable_context_window_activity(activity) {
            latest_index_by_turn.insert(activity.turn_id.clone(), index);
        }
    }
    if latest_index_by_turn.is_empty() {
        return activities;
    }
    activities
        .into_iter()
        .enumerate()
        .filter(|(index, activity)| {
            !is_resolvable_context_window_activity(activity) || latest_index_by_turn.get(&activity.turn_id) == Some(index)
        })
        .map(|(_, activity)| activity)
        .collect()
}

/// Identity used to retain only the newest lifecycle row for each call: the stable tool-call id, and else the
/// itemType/label/detail triple. Rows with no identity are left untouched.
///
/// The label normalisation mirrors the clients' `normalizeCompactToolLabel`: a completion's title may gain a trailing
/// "complete"/"completed" the in-flight updates lack.
fn tool_lifecycle_identity(activity: &ThreadActivityItem) -> Option<String> {
    let payload = record(Some(&activity.payload))?;
    if let Some(tool_use_id) = stable_tool_call_id(&activity.payload) {
        return Some(format!("id:{tool_use_id}"));
    }
    let item_type = as_trimmed_string(payload.get("itemType")).unwrap_or("");
    let label =
        re!(r"\s+(?:complete|completed)\s*$", "iu").replace(as_trimmed_string(payload.get("title")).unwrap_or(&activity.summary), "");
    let label = str16::trim(&label);
    let detail = as_trimmed_string(payload.get("detail")).unwrap_or("");
    if item_type.is_empty() && label.is_empty() && detail.is_empty() {
        return None;
    }
    Some([item_type, label, detail].concat())
}

/// Drop `tool.updated` rows a later `tool.completed` in the same turn already supersedes: once the call completes, the completion carries
/// the final state. The completion must come **after** the update within the turn: a later update belongs to a subsequent call reusing the
/// same identity and is still in flight.
fn drop_superseded_tool_updated_activities(activities: &[Rc<ThreadActivityItem>]) -> Vec<Rc<ThreadActivityItem>> {
    let mut latest_completion_by_key: HashMap<String, usize> = HashMap::new();
    for (index, activity) in activities.iter().enumerate() {
        if activity.activity_kind != "tool.completed" {
            continue;
        }
        let Some(identity) = tool_lifecycle_identity(activity) else {
            continue;
        };
        latest_completion_by_key.insert(coalesce_key(activity, &identity), index);
    }
    if latest_completion_by_key.is_empty() {
        return activities.to_vec();
    }
    activities
        .iter()
        .enumerate()
        .filter(|(index, activity)| {
            if activity.activity_kind != "tool.updated" {
                return true;
            }
            let Some(identity) = tool_lifecycle_identity(activity) else {
                return true;
            };
            latest_completion_by_key.get(&coalesce_key(activity, &identity)).is_none_or(|latest_completion| latest_completion <= index)
        })
        .map(|(_, activity)| activity.clone())
        .collect()
}

/// Slimming for one activity row, on the way OUT. The full payload stays on disk; `GET …/items/:itemId` is the one read that serves
/// it unslimmed. A row that is already small (`tool.updated` was slimmed at write time) keeps its `Rc`.
fn slim_activity(activity: &Rc<ThreadActivityItem>) -> Rc<ThreadActivityItem> {
    match slim_activity_payload(&activity.payload) {
        Cow::Borrowed(_) => activity.clone(),
        Cow::Owned(payload) => Rc::new(ThreadActivityItem {
            id: activity.id.clone(),
            tone: activity.tone,
            activity_kind: activity.activity_kind.clone(),
            summary: activity.summary.clone(),
            payload,
            turn_id: activity.turn_id.clone(),
            agent_id: activity.agent_id.clone(),
            parent_tool_use_id: activity.parent_tool_use_id.clone(),
            status: activity.status,
            created_at: activity.created_at.clone(),
            updated_at: activity.updated_at.clone(),
            origin: activity.origin.clone(),
        }),
    }
}

/// Slimming for a whole domain event, on the way out. Anything that is not an activity row, and a row that is already small, is
/// `Cow::Borrowed`. The live stream, a replay and the snapshot all need it: without it the per-stream byte budget is charged the full
/// persisted payload, and `payload.truncated` never reaches the UI.
pub fn slim_activity_event(event: &DomainEvent) -> Cow<'_, DomainEvent> {
    let DomainEventBody::ThreadActivityAppended(payload) = &event.body else {
        return Cow::Borrowed(event);
    };
    let slimmed = slim_activity(&payload.activity);
    if Rc::ptr_eq(&slimmed, &payload.activity) {
        return Cow::Borrowed(event);
    }
    Cow::Owned(DomainEvent::new(event.base.clone(), ThreadActivityAppendedPayload { activity: slimmed, origin: payload.origin.clone() }))
}

/// The read projection: the two snapshot-time drops, then slimming. Slimming is last because the drops match on `toolUseId`,
/// `itemType`, `title` and `detail`, and slimming can elide a `detail`. A row that needed no slimming keeps its `Rc`.
pub fn project_snapshot_activities(activities: &[Rc<ThreadActivityItem>]) -> Vec<Rc<ThreadActivityItem>> {
    drop_stale_context_window_activities(drop_superseded_tool_updated_activities(activities)).iter().map(slim_activity).collect()
}

#[cfg(test)]
#[path = "coalesce_test.rs"]
mod coalesce_test;
#[cfg(test)]
#[path = "coalesce_rows_test.rs"]
mod coalesce_rows_test;
