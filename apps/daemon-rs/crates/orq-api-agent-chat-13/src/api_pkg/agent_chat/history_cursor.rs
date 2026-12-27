//! Port of packages/api/src/agent-chat/history-cursor.ts
//!
//! The history page cursor. A cursor names the turn a page of older history ends BELOW: that turn's `requested_at` and id (the
//! tie-break between two turns requested at the same instant), plus the thread it belongs to and, when the page ends INSIDE
//! that turn, the event sequence it ends strictly below (`before_seq`). It is derived from CONTENT, never from an index row id,
//! so it survives an index rebuild and a revert.
//!
//! Opaque on the wire: `base64url(JSON {t, a, i, s?})`, unpadded, so it rides a query string as-is. A malformed cursor, or one
//! minted for another thread, decodes to `None`, which the host reads as "no cursor" (a first-page request), never as an error.

use rt::json;
use serde::Serialize;
use serde_json::Value;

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

/// The wire spelling. Short keys: the cursor rides every "load older" URL.
#[derive(Serialize)]
struct WireHistoryCursor<'a> {
    t: &'a str,
    a: &'a str,
    i: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    s: Option<i64>,
}

/// The cursor's wire spelling.
pub fn encode_history_cursor(cursor: &HistoryCursor) -> String {
    rt::base64::encode_url(json::stringify(&WireHistoryCursor {
        t: &cursor.thread_id,
        a: &cursor.before_anchor_at,
        i: &cursor.before_turn_id,
        s: cursor.before_seq,
    }))
}

/// The cursor `encoded` names, or `None` when it is not one of ours for `thread_id`. Never fails: the input is a query
/// parameter (one that is no string, as a repeated parameter, is the caller's `None`). Fields beyond `{t, a, i, s}` are
/// ignored, so a later build can add one without an older host rejecting its cursors.
pub fn decode_history_cursor(encoded: &str, thread_id: &str) -> Option<HistoryCursor> {
    let text = String::from_utf8(from_base64_url(encoded)?).ok()?;
    // `TextDecoder` drops one leading byte order mark.
    let value = json::parse(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()?;
    let value = value.as_object()?;
    let non_empty = |key: &str| json::non_empty(value.get(key).and_then(Value::as_str));
    if value.get("t").and_then(Value::as_str) != Some(thread_id) {
        return None;
    }
    let (before_anchor_at, before_turn_id) = (non_empty("a")?.to_owned(), non_empty("i")?.to_owned());
    let before_seq = match value.get("s") {
        None => None,
        Some(seq) => Some(json::int(seq).filter(|seq| *seq > 0)?),
    };
    Some(HistoryCursor { thread_id: thread_id.to_owned(), before_anchor_at, before_turn_id, before_seq })
}

/// The bytes of an unpadded base64url string, or `None`. Only the url-safe alphabet is accepted (a standard-base64 spelling of
/// the same bytes is not one of our cursors), and a length of `4n + 1` is never a whole byte count.
fn from_base64_url(encoded: &str) -> Option<Vec<u8>> {
    if !rt::re!(r"^[A-Za-z0-9_-]*$").test(encoded) || encoded.len() % 4 == 1 {
        return None;
    }
    // With the alphabet and the length checked, `atob` of the padded standard spelling cannot fail.
    Some(rt::base64::decode(encoded))
}

#[cfg(test)]
#[path = "history_cursor_test.rs"]
mod history_cursor_test;
