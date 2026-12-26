//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginReadParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginReadParams {
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub marketplace_path: Option<Option<AbsolutePathBuf>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub remote_marketplace_name: Option<Option<String>>,
    pub plugin_name: String,
}
