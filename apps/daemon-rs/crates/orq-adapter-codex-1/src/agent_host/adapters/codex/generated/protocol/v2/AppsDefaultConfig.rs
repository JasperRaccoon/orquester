//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsDefaultConfig.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppToolApproval, ApprovalsReviewer};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsDefaultConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub destructive_enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub open_world_enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_tools_approval_mode: Option<AppToolApproval>,
}
