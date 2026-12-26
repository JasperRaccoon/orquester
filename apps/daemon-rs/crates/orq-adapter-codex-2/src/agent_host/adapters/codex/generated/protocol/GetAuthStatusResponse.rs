//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/GetAuthStatusResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AuthMode;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAuthStatusResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub auth_method: Option<AuthMode>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub auth_token: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub requires_openai_auth: Option<bool>,
}
