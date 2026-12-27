//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSharePrincipal.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{PluginSharePrincipalRole, PluginSharePrincipalType};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSharePrincipal {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub principal_type: PluginSharePrincipalType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub principal_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub role: PluginSharePrincipalRole,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
}
