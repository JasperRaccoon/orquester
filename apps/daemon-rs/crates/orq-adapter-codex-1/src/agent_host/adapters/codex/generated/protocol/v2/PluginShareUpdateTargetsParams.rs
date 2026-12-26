//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareUpdateTargetsParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{PluginShareTarget, PluginShareUpdateDiscoverability};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareUpdateTargetsParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub remote_plugin_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub discoverability: PluginShareUpdateDiscoverability,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub share_targets: Vec<PluginShareTarget>,
}
