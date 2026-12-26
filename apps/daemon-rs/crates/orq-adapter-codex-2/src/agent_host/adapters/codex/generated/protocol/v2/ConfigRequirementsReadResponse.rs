//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigRequirementsReadResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ConfigRequirements;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigRequirementsReadResponse {
    /// Null if no requirements are configured (e.g. no requirements.toml/MDM entries).
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub requirements: Option<ConfigRequirements>,
}
