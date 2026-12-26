//! Port of packages/api/src/agent-chat/history-cursor.ts
//!
//! The history page cursor. A cursor names the turn a page of older history ends BELOW: that turn's `requested_at` and id (the
//! tie-break between two turns requested at the same instant), plus the thread it belongs to and, when the page ends INSIDE
//! that turn, the event sequence it ends strictly below (`before_seq`). It is derived from CONTENT, never from an index row id,
//! so it survives an index rebuild and a revert.
//!
//! Opaque on the wire: `base64url(JSON {t, a, i, s?})`, unpadded, so it rides a query string as-is. A malformed cursor, or one
//! minted for another thread, decodes to `None`, which the host reads as "no cursor" (a first-page request), never as an error.

/// Where a page of older history ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryCursor {
    pub thread_id: String,
    /// `requested_at` of the turn the page ends below (or inside, with `before_seq`).
    pub before_anchor_at: String,
    /// That turn's id.
    pub before_turn_id: String,
    /// When present, the page ends strictly below this event sequence INSIDE the turn named above: a turn larger than one page
    /// is walked in activity-sized blocks, and this is where the previous block began. `None`: ends at the start of that turn.
    pub before_seq: Option<i64>,
}

/// The cursor's wire spelling.
pub fn encode_history_cursor(cursor: &HistoryCursor) -> String {
    todo!()
}

/// The cursor `encoded` names, or `None` when it is not one of ours for `thread_id`. Never fails: the input is a query
/// parameter (one that is no string, as a repeated parameter, is the caller's `None`). Fields beyond `{t, a, i, s}` are
/// ignored, so a later build can add one without an older host rejecting its cursors.
pub fn decode_history_cursor(encoded: &str, thread_id: &str) -> Option<HistoryCursor> {
    todo!()
}
