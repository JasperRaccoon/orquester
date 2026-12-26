//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppLinksConfig, AppToolApproval, AppToolsConfig, ApprovalsReviewer, AppsDefaultConfig};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfigEntry {
    pub enabled: bool,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub destructive_enabled: Option<bool>,
    pub open_world_enabled: Option<bool>,
    pub default_tools_approval_mode: Option<AppToolApproval>,
    pub default_tools_enabled: Option<bool>,
    pub tools: Option<AppToolsConfig>,
    /// Per-account approval settings keyed by link ID.
    pub links: Option<AppLinksConfig>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfig {
    pub _default: Option<AppsDefaultConfig>,
    /// Every other key.
    #[serde(flatten)]
    pub extra: IndexMap<String, AppsConfigEntry>,
}
