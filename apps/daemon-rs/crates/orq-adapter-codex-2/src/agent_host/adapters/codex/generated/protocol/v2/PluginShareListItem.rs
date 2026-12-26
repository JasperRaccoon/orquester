//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareListItem.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::PluginSummary;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareListItem {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin: PluginSummary,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub local_plugin_path: Option<AbsolutePathBuf>,
}
