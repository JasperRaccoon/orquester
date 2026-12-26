//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GetAccountResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::Account;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAccountResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub account: Option<Account>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub requires_openai_auth: bool,
}
