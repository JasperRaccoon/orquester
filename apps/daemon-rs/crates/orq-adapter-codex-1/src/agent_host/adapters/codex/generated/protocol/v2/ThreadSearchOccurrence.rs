//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSearchOccurrence.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadSearchTextRange;

/// One visible message occurrence returned by [`ThreadSearchOccurrencesResponse`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSearchOccurrence {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub snippet: String,
    /// Match range within `snippet`, in UTF-16 code units.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub snippet_match_range: ThreadSearchTextRange,
    /// Opaque inclusive cursor accepted by `thread/turns/list` for this turn.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_cursor: String,
}
