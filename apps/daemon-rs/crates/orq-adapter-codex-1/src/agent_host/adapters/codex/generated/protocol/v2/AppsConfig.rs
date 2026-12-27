//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppLinksConfig, AppToolApproval, AppToolsConfig, ApprovalsReviewer, AppsDefaultConfig};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfigEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub destructive_enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub open_world_enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_tools_approval_mode: Option<AppToolApproval>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_tools_enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tools: Option<AppToolsConfig>,
    /// Per-account approval settings keyed by link ID.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub links: Option<AppLinksConfig>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub _default: Option<AppsDefaultConfig>,
    /// Every other key.
    #[serde(flatten)]
    pub extra: IndexMap<String, AppsConfigEntry>,
}
