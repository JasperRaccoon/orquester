//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GrantedPermissionProfile.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AdditionalFileSystemPermissions, AdditionalNetworkPermissions};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrantedPermissionProfile {
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub network: Option<AdditionalNetworkPermissions>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub file_system: Option<AdditionalFileSystemPermissions>,
}
