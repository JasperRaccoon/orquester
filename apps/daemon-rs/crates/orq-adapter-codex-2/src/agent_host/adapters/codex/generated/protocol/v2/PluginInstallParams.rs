//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInstallParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginInstallParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub marketplace_path: Option<Option<AbsolutePathBuf>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub remote_marketplace_name: Option<Option<String>>,
    /// Client-generated identifier used to correlate one installation attempt.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub install_attempt_id: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub plugin_name: String,
}
