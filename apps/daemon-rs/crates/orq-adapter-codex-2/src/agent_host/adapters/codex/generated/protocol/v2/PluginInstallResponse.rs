//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInstallResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{AppSummary, PluginAuthPolicy};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginInstallResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub auth_policy: PluginAuthPolicy,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub apps_needing_auth: Vec<AppSummary>,
}
