//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareDeleteParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareDeleteParams {
    pub remote_plugin_id: String,
}
