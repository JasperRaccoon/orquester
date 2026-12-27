//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareSaveResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareSaveResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub remote_plugin_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub share_url: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub can_publish_to_workspace: Option<bool>,
}
