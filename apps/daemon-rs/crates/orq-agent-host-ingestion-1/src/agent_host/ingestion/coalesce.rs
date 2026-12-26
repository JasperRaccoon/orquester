//! Port of apps/daemon/src/agent-host/ingestion/coalesce.ts
//!
//! `tool.updated` coalescing and the two snapshot-time drops (spec §5.6).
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
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadActivityItem};
use std::borrow::Cow;
use std::rc::Rc;

/// §5.6: the coalescing window.
pub const COALESCE_WINDOW_MS: i64 = 50;
/// §5.6: past this many pending rows the window is closed early.
pub const MAX_PENDING_UPDATES: usize = 512;

/// Retain only the latest in-flight update for each stable tool-call id in one run. Anonymous calls pass through. Survivors stay in
/// arrival order.
pub fn coalesce_tool_updates(activities: &[Rc<ThreadActivityItem>]) -> Vec<Rc<ThreadActivityItem>> {
    let _ = activities;
    todo!()
}

/// §5.6 slimming for a whole domain event, on the way out. Anything that is not an activity row, and a row that is already small, is
/// `Cow::Borrowed`. The live stream, a replay and the snapshot all need it: without it the per-stream byte budget is charged the full
/// persisted payload, and `payload.truncated` never reaches the UI (R5 #1).
pub fn slim_activity_event(event: &DomainEvent) -> Cow<'_, DomainEvent> {
    let _ = event;
    todo!()
}

/// The §5.6 read projection: the two snapshot-time drops, then slimming. Slimming is last because the drops match on `toolUseId`,
/// `itemType`, `title` and `detail`, and slimming can elide a `detail`. A row that needed no slimming keeps its `Rc`.
pub fn project_snapshot_activities(activities: &[Rc<ThreadActivityItem>]) -> Vec<Rc<ThreadActivityItem>> {
    let _ = activities;
    todo!()
}
