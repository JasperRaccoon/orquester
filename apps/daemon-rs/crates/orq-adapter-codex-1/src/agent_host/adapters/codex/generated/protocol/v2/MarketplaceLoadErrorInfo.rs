//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MarketplaceLoadErrorInfo.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceLoadErrorInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub marketplace_path: AbsolutePathBuf,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub message: String,
}
