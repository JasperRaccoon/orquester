//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FuzzyFileSearchSessionUpdateParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FuzzyFileSearchSessionUpdateParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub session_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub query: String,
}
