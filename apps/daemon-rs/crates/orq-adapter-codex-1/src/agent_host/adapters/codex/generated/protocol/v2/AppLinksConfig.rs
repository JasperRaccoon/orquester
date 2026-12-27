//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppLinksConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppToolApproval, ApprovalsReviewer};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppLinksConfigEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_tools_approval_mode: Option<AppToolApproval>,
}

/// Account settings for a single app.
pub type AppLinksConfig = IndexMap<String, AppLinksConfigEntry>;
