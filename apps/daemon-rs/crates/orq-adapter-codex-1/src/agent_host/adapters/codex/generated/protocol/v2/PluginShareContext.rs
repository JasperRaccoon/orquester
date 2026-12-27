//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareContext.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{PluginShareDiscoverability, PluginSharePrincipal};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareContext {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub remote_plugin_id: String,
    /// Version of the remote shared plugin release when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub remote_version: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub discoverability: Option<PluginShareDiscoverability>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub share_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub creator_account_user_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub creator_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub share_principals: Option<Vec<PluginSharePrincipal>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub can_publish_to_workspace: Option<bool>,
}
