//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BrowserUseRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::BrowserUseOriginPolicy;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserUseRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_webmcp: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_history_access: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub disable_auto_review: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_global_persistent_approval: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_origin_policy: Option<BrowserUseOriginPolicy>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub origins: Option<IndexMap<String, BrowserUseOriginPolicy>>,
}
