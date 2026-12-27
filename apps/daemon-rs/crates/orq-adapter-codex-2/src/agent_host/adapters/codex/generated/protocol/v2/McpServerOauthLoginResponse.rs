//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerOauthLoginResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerOauthLoginResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub authorization_url: String,
}
