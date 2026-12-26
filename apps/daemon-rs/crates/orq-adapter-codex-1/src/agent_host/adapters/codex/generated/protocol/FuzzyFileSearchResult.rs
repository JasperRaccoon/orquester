//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchResult.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::FuzzyFileSearchMatchType;

/// Superset of [`codex_file_search::FileMatch`]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FuzzyFileSearchResult {
    pub root: String,
    pub path: String,
    pub match_type: FuzzyFileSearchMatchType,
    pub file_name: String,
    pub score: i64,
    pub indices: Option<Vec<i64>>,
}
