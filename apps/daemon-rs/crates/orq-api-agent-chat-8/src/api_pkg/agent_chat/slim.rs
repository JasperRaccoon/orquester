//! Port of packages/api/src/agent-chat/slim.ts
//!
//! Activity payload slimming (spec §5.6). From T3 Code (MIT) `apps/server/src/orchestration/ActivityPayloadProjection.ts`.
//!
//! The full payload is persisted and this runs before anything goes on the wire, with one exception: a `tool.updated` row
//! is persisted already slimmed, because a streaming update's `data` carries the whole tool output accumulated so far, so
//! persisting it verbatim writes O(N²) bytes for one tool call. The matching `tool.completed` row persists the full
//! payload and is what `GET …/items/:itemId` reads.
//!
//! Rules the implementation owes:
//! - cap any string at [`SLIM_MAX_STRING_BYTES`] on the wire, and stamp `truncated: true` so the UI can offer "load full
//!   output";
//! - rebuild `payload.data` from an allow-list rather than truncating in place: the size is in the structure;
//! - an MCP tool call keeps `type, id, tool, server, status, arguments, appContext, error, durationMs` and nothing else,
//!   and its `result` is reduced to a one-line summary; but a row the ingestion marked as its own session tool's keeps
//!   `data.sessionTool` (its bare name, plus the fields of `SESSION_TOOL_REFERENCE_KEYS`), the same after a second slim;
//! - a completed MCP call whose app the adapter captured keeps `data.mcpApp`, only once it names the row's own server and
//!   tool, the same after a second slim;
//! - a Codex `image_generation` row keeps its stored image's reference, `data.imageRef`;
//! - tool text output is summarised to the first meaningful line, elided at 84 characters, or to `"N lines"` when there is
//!   no single renderable line;
//! - changed files are a path list, at most 12 entries and 4 levels deep;
//! - a payload whose top-level `status` is `completed` while its nested item status is `failed` or `declined` is
//!   re-stamped with the item status, so a failed tool never renders as a success.
//!
//! Only `payload.data` is rebuilt; every other top-level field survives untouched (bar the string cap). That is
//! load-bearing: the roster fold (§7.6), the presentation resolver (§7.2) and the goal fold (goals §4.4) read the top level
//! of a SLIMMED payload.

use serde_json::Value;
use std::borrow::Cow;

/// Any string in an activity payload is capped at this many UTF-8 bytes on the wire (not UTF-16 units: a CJK string would
/// then be four times the stated cap).
pub const SLIM_MAX_STRING_BYTES: usize = 16 * 1024;

/// The single choke point every read passes through (§5.6). `Cow::Borrowed` is TS's "the same reference": nothing needed
/// slimming, and the caller keeps its row.
pub fn slim_activity_payload(payload: &Value) -> Cow<'_, Value> {
    todo!()
}
