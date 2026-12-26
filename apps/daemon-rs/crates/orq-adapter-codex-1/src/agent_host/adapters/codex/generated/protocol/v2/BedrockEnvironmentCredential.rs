//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BedrockEnvironmentCredential.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AwsCredentialType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BedrockEnvironmentCredential {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub r#type: AwsCredentialType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub region: Option<String>,
}
