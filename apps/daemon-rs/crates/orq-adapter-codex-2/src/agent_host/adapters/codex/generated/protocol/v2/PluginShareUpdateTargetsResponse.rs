//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareUpdateTargetsResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{PluginShareDiscoverability, PluginSharePrincipal};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginShareUpdateTargetsResponse {
    pub principals: Vec<PluginSharePrincipal>,
    pub discoverability: PluginShareDiscoverability,
}
