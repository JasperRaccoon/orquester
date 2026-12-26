//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PermissionsRequestApprovalResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{GrantedPermissionProfile, PermissionGrantScope};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionsRequestApprovalResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub permissions: GrantedPermissionProfile,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub scope: PermissionGrantScope,
    /// Review every subsequent command in this turn before normal sandboxed execution.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub strict_auto_review: Option<bool>,
}
