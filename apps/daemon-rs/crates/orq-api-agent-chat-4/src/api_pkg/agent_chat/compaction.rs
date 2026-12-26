//! Port of packages/api/src/agent-chat/compaction.ts
//!
//! The conversation's compaction marker (spec §7.3, §5.5): one rule for every reader. The provider holds nothing from
//! before the LAST settled compaction of the conversation, so "rewind to here" stops there. The MCP's `revert_session`
//! and the host's thread index (whose `markers` rows a history page's `rewindable` reads) call it here; the UI's window
//! gates (`rows.logic.ts`, `history.logic.ts`) compose the same parts, and a change to the rule must be mirrored there.
//! A row is the conversation's settled compaction marker when
//!
//! - it is a compaction marker at all ([`is_compaction_activity`]): a `context-compaction` activity, or the legacy
//!   `thread.state.changed {state: "compacted"}` an older log recorded instead;
//! - it is settled ([`compaction_marker_state`] is `Compacted`): one still running, or one that failed, dropped nothing;
//! - it is the conversation's own ([`is_agent_owned_activity`] is false): a subagent compacting its context leaves the
//!   parent's untouched, and its row never reaches the parent timeline (§7.2).
//!
//! The host's index stores rows derived by this rule, so changing it means bumping `INDEX_SCHEMA_VERSION`. The fold's
//! retention keeps every row [`is_compaction_activity`] names out of the parent window's eviction, so changing that part
//! also means bumping `FOLD_SNAPSHOT_VERSION`.

use super::thread::{ThreadActivityItem, ThreadItem};

rt::string_enum! {
    /// The three states a compaction marker comes in (mirrors `RuntimeThreadState`'s compaction arm). `Compacting` is a
    /// **phase, not an event**: the provider is rewriting the conversation right now, so it renders as the live
    /// placeholder's label rather than as a divider claiming a compaction that has not happened yet.
    pub enum CompactionMarkerState {
        Compacting = "compacting",
        Compacted = "compacted",
        CompactionFailed = "compaction-failed",
    }
}

/// A compaction marker, in any phase and of any owner: both spellings.
pub fn is_compaction_activity(_activity: &ThreadActivityItem) -> bool {
    todo!()
}

/// Which of the three markers this activity is (§7.3). **Anything unreadable is `Compacted`**: an old log only ever
/// recorded the settled marker, and reading an unknown spelling as an in-flight phase would leave a resumed thread
/// shimmering "Compacting context…" for ever.
pub fn compaction_marker_state(_activity: &ThreadActivityItem) -> CompactionMarkerState {
    todo!()
}

/// A row a subagent owns: a non-blank `agentId` on the row or on its payload. The ownership half of the UI's
/// quiet-timeline rule (§7.2): such a row renders only in its agent's drill-in, never in the parent timeline.
pub fn is_agent_owned_activity(_activity: &ThreadActivityItem) -> bool {
    todo!()
}

/// A compaction marker of the conversation itself, in any phase: the markers the parent timeline shows. The thread index
/// keeps one `markers` row for each, its kind [`compaction_marker_state`].
pub fn is_conversation_compaction_activity(_activity: &ThreadActivityItem) -> bool {
    todo!()
}

/// The conversation's settled compaction marker: the provider no longer holds anything from before it, so no rewind may
/// cut across it (§5.5).
pub fn is_settled_conversation_compaction(_item: &ThreadItem) -> bool {
    todo!()
}
