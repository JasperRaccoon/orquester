//! Port of apps/daemon/src/agent-host/adapters/codex/child-routing.ts
//!
//! Codex adapter: routing notifications that belong to a COLLAB CHILD thread (spec §4.5 Codex "Trap"; R3 finding 2).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexSessionRuntime.ts:1080-1131` (`routeCodexChildNotification`).
//!
//! Codex runs collab children as **separate threads on the same `app-server` connection**. Every notification therefore carries a
//! `threadId`, and one that is not ours must never be folded into our own turn: a child's `turn/started` would overwrite the active turn
//! and reset the usage baseline, its `turn/completed` would settle the parent's live turn, and its `thread/compacted`,
//! `thread/archived` or repeat `thread/started` would rewrite the parent's thread state.
//!
//! Unknown child methods default to "pass to parent", not "drop": two shipped bugs came from a catch-all.
use serde_json::Value;

/// What to do with a notification whose `threadId` is not the session's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexChildNotificationRoute {
    /// The child's own lifecycle and its own calls: `task.*` rows and item rows on the child's agent id, never the parent's turn.
    AgentEvent,
    /// Parent-owned or unknown: forwarded unchanged.
    Parent,
    /// Child chatter that would rewrite parent state if forwarded.
    Drop,
}

/// The child's own lifecycle, and the rows of its own calls.
///
/// *T3: `CodexSessionRuntime.ts:1084-1095`*, which stops at `item/started` and `item/completed` and reads them as progress. Here a child's
/// call is its own tool row, so the four notifications that move a call (a file change's patch updates, both output streams, an MCP
/// call's progress) are the child's too: dropped, a Codex drill-in never showed a command's output, and passed to the parent, a child's
/// MCP progress named the child's raw item id and no owner, and wrote nothing.
const CHILD_AGENT_EVENT_METHODS: &[&str] = &[
    "turn/started",
    "turn/completed",
    "thread/status/changed",
    "thread/tokenUsage/updated",
    "thread/settings/updated",
    "model/rerouted",
    "item/started",
    "item/completed",
    "item/fileChange/patchUpdated",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "item/mcpToolCall/progress",
    "thread/closed",
    "error",
];

/// Child chatter. The three `thread/*` lifecycle entries and the repeat `thread/started` are the load-bearing ones: the parent adapter maps
/// them onto the PARENT thread, so a child compacting would rewrite the parent's state. The child's text streams stay here: its message
/// and reasoning items are no rows of its drill-in.
///
/// *T3: `CodexSessionRuntime.ts:1097-1119`*, less the call notifications above that T3 drops, plus the two goal notifications, which T3
/// does not map: a collab child has the goal tools too, a goal it sets is announced on its own thread id, and the parent maps every goal
/// notification onto the thread's one goal (goals §6.2).
const CHILD_CHATTER_METHODS: &[&str] = &[
    "item/agentMessage/delta",
    "item/reasoning/textDelta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/summaryPartAdded",
    "item/plan/delta",
    "turn/plan/updated",
    "turn/diff/updated",
    "thread/name/updated",
    "rawResponseItem/completed",
    "thread/archived",
    "thread/unarchived",
    "thread/compacted",
    "thread/started",
    "thread/goal/updated",
    "thread/goal/cleared",
];

/// A collab child's item, as the host knows it: the provider's own item id namespaced by the child's thread. A child is a separate thread
/// on the same connection with ids of its own, so its `call_1` must never be taken for the parent's `call_1`: ingestion, the fold and the
/// host's output join all key a call on its item id (`toolUseId`). Opaque everywhere: nothing parses it, and the provider's own id stays
/// in `providerRefs.providerItemId`.
pub fn child_item_id(child_thread_id: &str, item_id: &str) -> String {
    format!("codex-child:{child_thread_id}:{item_id}")
}

/// Where a notification about a collab child goes.
pub fn route_codex_child_notification(method: &str) -> CodexChildNotificationRoute {
    if CHILD_AGENT_EVENT_METHODS.contains(&method) {
        CodexChildNotificationRoute::AgentEvent
    } else if CHILD_CHATTER_METHODS.contains(&method) {
        CodexChildNotificationRoute::Drop
    } else {
        // Unknown, or parent-owned (`serverRequest/resolved`, approvals, …).
        CodexChildNotificationRoute::Parent
    }
}

/// The `threadId` a notification is about, or `None` when the shape carries none (or an empty one).
///
/// `thread/started` nests it under `thread.id` (fixtures README obs. 1), and `account/rateLimits/updated` is connection-scoped, so it has
/// none at all: `None` means "not thread-scoped", which the caller treats as ours.
pub fn notification_thread_id<'a>(method: &str, params: &'a Value) -> Option<&'a str> {
    let id = if method == "thread/started" { params.get("thread")?.get("id") } else { params.get("threadId") };
    id?.as_str().filter(|id| !id.is_empty())
}

#[cfg(test)]
#[path = "child_routing_test.rs"]
mod child_routing_test;
