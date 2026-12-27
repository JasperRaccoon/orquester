//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchSessionStartParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FuzzyFileSearchSessionStartParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub session_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub roots: Vec<String>,
}
