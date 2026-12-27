//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ChatgptAuthTokensRefreshResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatgptAuthTokensRefreshResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub access_token: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub chatgpt_account_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub chatgpt_plan_type: Option<String>,
}
