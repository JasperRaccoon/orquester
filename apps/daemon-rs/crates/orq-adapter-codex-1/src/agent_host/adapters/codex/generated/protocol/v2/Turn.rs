//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Turn.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ThreadItem, TurnError, TurnItemsView, TurnStatus};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Turn {
    /// Identifier for this turn. Codex-generated turn IDs are UUIDv7.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Thread items currently included in this turn payload.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub items: Vec<ThreadItem>,
    /// Describes how much of `items` has been loaded for this turn.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub items_view: TurnItemsView,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: TurnStatus,
    /// Only populated when the Turn's status is failed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error: Option<TurnError>,
    /// Unix timestamp (in seconds) when the turn started.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub started_at: Option<i64>,
    /// Unix timestamp (in seconds) when the turn completed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub completed_at: Option<i64>,
    /// Duration between turn start and completion in milliseconds, if known.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub duration_ms: Option<i64>,
}
