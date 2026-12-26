//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BrowserUseOriginPolicy.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AllowDenyRequirement, BrowserUseAccessApprovalLifetime};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserUseOriginPolicy {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub access: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub downloads: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub uploads: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub full_cdp_access: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub auto_review: Option<AllowDenyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub persistent_approval: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub access_approval_lifetime: Option<BrowserUseAccessApprovalLifetime>,
}
