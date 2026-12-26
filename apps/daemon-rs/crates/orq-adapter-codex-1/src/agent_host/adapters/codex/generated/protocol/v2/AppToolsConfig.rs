//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppToolsConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::AppToolApproval;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppToolsConfigEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub approval_mode: Option<AppToolApproval>,
}

pub type AppToolsConfig = IndexMap<String, AppToolsConfigEntry>;
