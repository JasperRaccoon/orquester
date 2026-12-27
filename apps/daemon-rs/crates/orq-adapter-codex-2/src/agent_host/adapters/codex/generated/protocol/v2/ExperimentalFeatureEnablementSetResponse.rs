//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExperimentalFeatureEnablementSetResponse.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExperimentalFeatureEnablementSetResponse {
    /// Feature enablement entries updated by this request.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub enablement: IndexMap<String, bool>,
}
