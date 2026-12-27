//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FuzzyFileSearchParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub query: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub roots: Vec<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub cancellation_token: Option<String>,
}
