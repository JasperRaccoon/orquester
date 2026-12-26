//! Port of apps/daemon/src/agent-host/adapters/opencode/history.ts
//!
//! Agent host: replaying an OpenCode conversation that this host never saw (E6, `AgentAdapter.projectHistory`).
//!
//! A thread adopted from a `ses_…` the daemon did not drive has no `events.ndjson` behind it: the transcript lives only in OpenCode's
//! own store. `GET /session/:id/message` is that store, and `readThread` already reads it, so this turns that snapshot into the same
//! `RuntimeEvent`s a live turn produces, and the timeline folds history and live traffic through one path.
//!
//! **Pure and synchronous.** No HTTP, no clock, no ids beyond the ones the caller supplies.
//!
//! Three things it deliberately does NOT do:
//! - **No usage.** Every replayed turn carries `tokenUsage {usageStatus: "unavailable"}`. The `step-finish` parts do hold token counts,
//!   but attributing them to a turn needs the live ownership bookkeeping of `state.rs`; a number made up here would put a wrong cost in
//!   the UI.
//! - **No requests.** An approval answered days ago is not actionable, and replaying `request.opened` would re-open a card nothing can
//!   resolve.
//! - **No deltas.** History is complete text; it arrives as finished `item.completed` rows rather than a stream of `content.delta`.
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ThreadSnapshot};
use std::rc::Rc;

/// What a replay takes from its caller.
#[derive(Clone)]
pub struct ProjectHistoryContext {
    pub event_id: Rc<dyn Fn() -> String>,
    /// Fallback stamp for an item whose own `time` the provider did not record.
    pub now_iso: Rc<dyn Fn() -> String>,
}

/// [`ThreadSnapshot`] → the events a live turn would have produced.
///
/// `items` is opaque by contract (§4.1), so this is the only place that knows the snapshot's OpenCode shape: `[userInfo?, assistantInfo,
/// ...parts]`, which is what `readThread` packs.
pub fn project_open_code_history(snapshot: &ThreadSnapshot, ctx: &ProjectHistoryContext) -> Vec<RuntimeEvent> {
    todo!()
}
