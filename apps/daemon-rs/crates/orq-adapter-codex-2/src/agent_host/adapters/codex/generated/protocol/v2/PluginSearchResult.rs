//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchResult.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::PluginSummary;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchResult {
    pub plugin: PluginSummary,
    pub marketplace_name: String,
    pub marketplace_path: Option<AbsolutePathBuf>,
}
