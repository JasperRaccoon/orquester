//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareSaveParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{PluginShareDiscoverability, PluginShareTarget};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareSaveParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin_path: AbsolutePathBuf,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub remote_plugin_id: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub discoverability: Option<Option<PluginShareDiscoverability>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub share_targets: Option<Option<Vec<PluginShareTarget>>>,
}
