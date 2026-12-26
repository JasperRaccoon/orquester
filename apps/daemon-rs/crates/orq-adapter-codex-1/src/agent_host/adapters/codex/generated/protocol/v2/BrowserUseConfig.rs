//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BrowserUseConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::BrowserUseOriginPolicyConfig;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserUseConfig {
    pub allow_history_access: Option<bool>,
    pub default_origin_policy: Option<BrowserUseOriginPolicyConfig>,
    pub origins: Option<IndexMap<String, BrowserUseOriginPolicyConfig>>,
}
