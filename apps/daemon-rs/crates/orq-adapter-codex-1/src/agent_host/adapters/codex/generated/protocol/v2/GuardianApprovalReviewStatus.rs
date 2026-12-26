//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianApprovalReviewStatus.ts

crate::string_enum! {
    /// [UNSTABLE] Lifecycle state for an approval auto-review.
    pub enum GuardianApprovalReviewStatus {
        InProgress = "inProgress",
        Approved = "approved",
        Denied = "denied",
        TimedOut = "timedOut",
        Aborted = "aborted",
    }
}
