//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MockExperimentalMethodResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MockExperimentalMethodResponse {
    /// Echoes the input `value`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub echoed: Option<String>,
}
