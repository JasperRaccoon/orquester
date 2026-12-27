//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AutoReviewDecisionSource.ts

crate::string_enum! {
    /// [UNSTABLE] Source that produced a terminal approval auto-review decision.
    pub enum AutoReviewDecisionSource {
        Agent = "agent",
    }
}
