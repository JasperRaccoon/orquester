//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::FuzzyFileSearchResult;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FuzzyFileSearchResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub files: Vec<FuzzyFileSearchResult>,
}
