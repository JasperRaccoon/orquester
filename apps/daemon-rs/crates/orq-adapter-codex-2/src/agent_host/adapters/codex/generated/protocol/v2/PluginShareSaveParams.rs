//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareSaveParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{PluginShareDiscoverability, PluginShareTarget};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareSaveParams {
    pub plugin_path: AbsolutePathBuf,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub remote_plugin_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub discoverability: Option<Option<PluginShareDiscoverability>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub share_targets: Option<Option<Vec<PluginShareTarget>>>,
}
