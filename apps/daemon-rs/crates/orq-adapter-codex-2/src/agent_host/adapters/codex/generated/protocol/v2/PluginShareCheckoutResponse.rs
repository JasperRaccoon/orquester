//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareCheckoutResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareCheckoutResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub remote_plugin_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin_name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin_path: AbsolutePathBuf,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub marketplace_path: AbsolutePathBuf,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub remote_version: Option<String>,
}
