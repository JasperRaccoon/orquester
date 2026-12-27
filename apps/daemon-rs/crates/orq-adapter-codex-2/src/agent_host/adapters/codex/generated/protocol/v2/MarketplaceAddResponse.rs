//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceAddResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceAddResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub installed_root: AbsolutePathBuf,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub already_added: bool,
}
