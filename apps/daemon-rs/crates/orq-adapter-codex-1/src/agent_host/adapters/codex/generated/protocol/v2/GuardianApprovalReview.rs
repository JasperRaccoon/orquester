//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianApprovalReview.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{GuardianApprovalReviewStatus, GuardianRiskLevel, GuardianUserAuthorization};

/// [UNSTABLE] Temporary approval auto-review payload used by
/// `item/autoApprovalReview/*` notifications. This shape is expected to change
/// soon.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuardianApprovalReview {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: GuardianApprovalReviewStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub risk_level: Option<GuardianRiskLevel>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub user_authorization: Option<GuardianUserAuthorization>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub rationale: Option<String>,
}
