//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BrowserUseConfig.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::BrowserUseOriginPolicyConfig;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserUseConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_history_access: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_origin_policy: Option<BrowserUseOriginPolicyConfig>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub origins: Option<IndexMap<String, BrowserUseOriginPolicyConfig>>,
}
