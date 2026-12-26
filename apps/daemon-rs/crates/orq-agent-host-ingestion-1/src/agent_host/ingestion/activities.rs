//! Port of apps/daemon/src/agent-host/ingestion/activities.ts
//!
//! The pure half of ingestion: one [`RuntimeEvent`] in, zero or more [`ThreadActivityItem`] rows out (spec §5.1 "Ingestion rules").
//! Nothing here touches state, time or the sink. The stateful half (message buffering, segmenting, session status, coalescing) is
//! `ingestion/index.ts`.
//!
//! The rules enforced here, once, so no adapter decides them:
//! - `request.opened` / `request.resolved` become `approval.requested` / `approval.resolved`, **except** `tool_user_input`, which is
//!   dropped because it is a question, not an approval; the native request type is rewritten to the canonical kind and **both** are
//!   persisted;
//! - a resolution marked `withdrawn` (nobody answered, and the wait on it has ended) becomes the host's own cancelled row, the one a
//!   Stop writes (`cancelled_request_activity`), never "Approval resolved" / "User input submitted";
//! - item lifecycle rows exist only for the tool-shaped item types (`is_tool_lifecycle_item_type`);
//! - `thread.token-usage.updated` becomes `context-window.updated`, dropped when `usedTokens` is negative;
//! - `task.*` rows carry the whole linkage bundle on **every** row, with `agentKind` stamped once here;
//! - an agent's launch prompt rides its `task.started` row verbatim, bounded at rest by `TASK_PROMPT_MAX_CHARS` alone, never by the
//!   180-character detail cap (§7.6);
//! - `thread.goal.updated` becomes one `goal.updated` row carrying its payload verbatim: a hidden `progress` tick under one stable id
//!   per thread, replaced in place; a goal event replayed from history becomes none (goals §4.3);
//! - `auth.status` and `account.rate-limits.updated` are not thread facts and produce nothing (§6.3 updates the provider snapshot).
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ThreadActivityItem};
use serde_json::{Map, Value};

/// The `TaskAgentLinkage` bundle of a task payload, `agentKind` first, copied onto every task row so a client fold can rebuild an agent
/// whose `task.started` row aged out of activity retention (§4.2). `agentKind` is stamped here and ONLY here: persisted rows are
/// self-describing and clients trust the stamp. A key the payload holds as null is copied; an absent one is not.
pub fn task_linkage_activity_fields(payload: &Map<String, Value>) -> Map<String, Value> {
    let _ = payload;
    todo!()
}

/// What [`runtime_event_to_activities`] needs that is not on the event itself; the default is `{}`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RuntimeEventToActivitiesOptions<'a> {
    /// The remembered description for a `task.completed` row: task names arrive on `task.started`/`task.progress`, not on the completion.
    pub task_title: Option<&'a str>,
    /// The host's registered session-tool names (design 2026-10-14 §1.5); absent = none.
    pub session_tool_names: Option<&'a IndexSet<String>>,
}

/// Translate one runtime event into the activity rows it produces. Pure.
pub fn runtime_event_to_activities(event: &RuntimeEvent, options: RuntimeEventToActivitiesOptions<'_>) -> Vec<ThreadActivityItem> {
    let _ = (event, options);
    todo!()
}
