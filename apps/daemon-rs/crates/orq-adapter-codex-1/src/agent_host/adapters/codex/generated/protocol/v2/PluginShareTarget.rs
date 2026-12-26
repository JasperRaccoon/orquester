//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginShareTarget.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{PluginSharePrincipalType, PluginShareTargetRole};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginShareTarget {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub principal_type: PluginSharePrincipalType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub principal_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub role: PluginShareTargetRole,
}
