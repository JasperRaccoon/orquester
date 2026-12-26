//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PermissionsRequestApprovalParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;
use crate::agent_host::adapters::codex::generated::protocol::v2::RequestPermissionProfile;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionsRequestApprovalParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environment_id: Option<String>,
    /// Unix timestamp (in milliseconds) when this approval request started.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub started_at_ms: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: LegacyAppPathString,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub permissions: RequestPermissionProfile,
}
