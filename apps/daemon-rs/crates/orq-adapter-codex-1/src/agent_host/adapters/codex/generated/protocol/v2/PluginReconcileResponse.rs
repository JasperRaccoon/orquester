//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginReconcileResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::PluginReconcileChangedPlugin;

/// Bundle and installed-state changes observed by this pass, not a runtime-readiness
/// acknowledgement or a cumulative diff since the client's last request. Other metadata-only
/// changes are not listed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginReconcileResponse {
    /// Plugins affected by bundle changes, enablement changes, or removals.
    /// Installed-state changes compare against the previous cached snapshot, including
    /// cached reinstalls. Removal hints survive cache cleanup failures; unchanged plugins are omitted.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub changed_plugins: Vec<PluginReconcileChangedPlugin>,
    /// Backend remote plugin IDs whose bundle or identity update failed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failed_remote_plugin_ids: Vec<String>,
    /// Subset of failures for which the requested bundle could not be materialized.
    /// A previously cached version may still be available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failed_materialization_remote_plugin_ids: Vec<String>,
}
