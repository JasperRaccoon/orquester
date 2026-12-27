//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSearchOccurrencesParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for searching visible message occurrences within one paginated thread.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSearchOccurrencesParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Case-insensitive literal substring to find in visible user messages and final assistant
    /// messages.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub search_term: String,
    /// Opaque cursor returned by a previous call for the same thread and search term.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional occurrence page size.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
}
