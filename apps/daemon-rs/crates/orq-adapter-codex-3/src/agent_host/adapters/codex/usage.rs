//! Port of apps/daemon/src/agent-host/adapters/codex/usage.ts
//!
//! Codex adapter: token usage and rate limits (spec §4.2, §4.1).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexAdapter.ts:538-617, 1589, 2417-2444`.
//!
//! `thread/tokenUsage/updated` carries **both** `total` (the thread) and `last` (the most recent model call), plus
//! `modelContextWindow` (fixtures README observation 6). So there is no running sum: a turn's total is the `total` observed at its
//! end minus the `total` observed when it started, because the notification fires three to five times per turn.
//!
//! `turn/completed` carries **no** token usage at all, so the adapter stamps it from the last observed notification.
use super::generated::protocol::v2::{RateLimitSnapshot, ThreadTokenUsageUpdatedNotification};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderUsageWindow, ThreadTokenUsage, TurnTokenUsage};

/// How a turn ended, for [`CodexUsageTracker::complete_turn`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompleteTurnOptions {
    pub interrupted: bool,
    pub has_subagents: bool,
}

/// Per-thread usage accumulator. One instance per live session, shared as `Rc` with its normaliser: `&self` methods over cells.
#[derive(Default)]
pub struct CodexUsageTracker {}

impl CodexUsageTracker {
    /// `new CodexUsageTracker()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the state at the start of a turn, so its delta is computable.
    pub fn begin_turn(&self, turn_id: &str) {
        let _ = turn_id;
        todo!()
    }

    /// Feed one `thread/tokenUsage/updated`. Returns the thread-level snapshot.
    pub fn observe(&self, notification: &ThreadTokenUsageUpdatedNotification) -> ThreadTokenUsage {
        let _ = notification;
        todo!()
    }

    /// The current context-meter snapshot (§7.6).
    ///
    /// The numerator is the **last model call**, never `total`: `total` is the thread's cumulative spend across every turn. Codex's
    /// own TUI measures `last.total_tokens − last.reasoning_output_tokens` against `model_context_window`: reasoning output is
    /// billed but dropped from the next request, so it never occupies the window.
    pub fn thread_usage(&self) -> ThreadTokenUsage {
        todo!()
    }

    /// Settle a turn's usage: `complete` when the delta is real; `partial` for an interrupted turn, whose counts are valid but not
    /// the whole story; `unavailable` when the turn produced no observation at all (§4.5).
    pub fn complete_turn(&self, turn_id: &str, options: CompleteTurnOptions) -> TurnTokenUsage {
        let _ = (turn_id, options);
        todo!()
    }
}

/// A rate-limit snapshot as usage windows (§4.1). `limitId` is the stable per-window id the sparse merge needs; a snapshot without
/// one falls back to `"codex"` so a later update still lands on the same row. `windowDurationMins: 10080` is the weekly window
/// (fixtures README observation 18).
pub fn usage_windows_from_rate_limits(snapshot: &RateLimitSnapshot) -> Vec<ProviderUsageWindow> {
    let _ = snapshot;
    todo!()
}
