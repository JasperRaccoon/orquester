//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ItemGuardianApprovalReviewCompletedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AutoReviewDecisionSource, GuardianApprovalReview, GuardianApprovalReviewAction};

/// [UNSTABLE] Temporary notification payload for approval auto-review. This
/// shape is expected to change soon.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemGuardianApprovalReviewCompletedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    /// Unix timestamp (in milliseconds) when this review started.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub started_at_ms: i64,
    /// Unix timestamp (in milliseconds) when this review completed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub completed_at_ms: i64,
    /// Stable identifier for this review.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review_id: String,
    /// Identifier for the reviewed item or tool call when one exists.
    ///
    /// In most cases, one review maps to one target item. The exceptions are
    /// - execve reviews, where a single command may contain multiple execve
    ///   calls to review (only possible when using the shell_zsh_fork feature)
    /// - stdin reviews, which refer to the existing parent command item and
    ///   have a separate approval ID in the action payload
    /// - network policy reviews, where there is no target item
    ///
    /// A network call is triggered by a CommandExecution item, so having a
    /// target_item_id set to the CommandExecution item would be misleading
    /// because the review is about the network call, not the command execution.
    /// Therefore, target_item_id is set to None for network policy reviews.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub target_item_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub decision_source: AutoReviewDecisionSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review: GuardianApprovalReview,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub action: GuardianApprovalReviewAction,
}
