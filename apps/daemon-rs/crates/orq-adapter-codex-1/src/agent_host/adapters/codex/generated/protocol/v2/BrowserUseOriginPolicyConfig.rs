//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BrowserUseOriginPolicyConfig.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AllowDenyRequirement;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserUseOriginPolicyConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub access: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub downloads: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub uploads: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub full_cdp_access: Option<AllowDenyRequirement>,
}
