//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchResult.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::FuzzyFileSearchMatchType;

/// Superset of [`codex_file_search::FileMatch`]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FuzzyFileSearchResult {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub root: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub match_type: FuzzyFileSearchMatchType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub file_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub score: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub indices: Option<Vec<i64>>,
}
