//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareUpdateTargetsResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{PluginShareDiscoverability, PluginSharePrincipal};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginShareUpdateTargetsResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub principals: Vec<PluginSharePrincipal>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub discoverability: PluginShareDiscoverability,
}
