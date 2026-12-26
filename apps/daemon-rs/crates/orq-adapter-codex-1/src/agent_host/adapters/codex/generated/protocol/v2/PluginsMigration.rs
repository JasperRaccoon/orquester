//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginsMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginsMigration {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_names: Vec<String>,
}
