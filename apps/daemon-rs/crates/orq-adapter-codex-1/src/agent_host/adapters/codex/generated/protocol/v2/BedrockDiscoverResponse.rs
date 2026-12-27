//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BedrockDiscoverResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{BedrockAwsProfile, BedrockEnvironmentCredential};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BedrockDiscoverResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub profiles: Vec<BedrockAwsProfile>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environment_credentials: Vec<BedrockEnvironmentCredential>,
}
