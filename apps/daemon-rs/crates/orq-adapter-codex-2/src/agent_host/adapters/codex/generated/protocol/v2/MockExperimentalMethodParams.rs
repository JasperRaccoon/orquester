//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MockExperimentalMethodParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MockExperimentalMethodParams {
    /// Test-only payload field.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub value: Option<Option<String>>,
}
