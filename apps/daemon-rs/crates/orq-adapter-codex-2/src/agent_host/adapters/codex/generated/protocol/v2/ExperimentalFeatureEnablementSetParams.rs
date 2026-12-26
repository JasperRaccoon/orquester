//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExperimentalFeatureEnablementSetParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExperimentalFeatureEnablementSetParams {
    /// Process-wide runtime feature enablement keyed by canonical feature name.
    ///
    /// Only named features are updated. Omitted features are left unchanged.
    /// Send an empty map for a no-op.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub enablement: IndexMap<String, bool>,
}
