//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianRiskLevel.ts

crate::string_enum! {
    /// [UNSTABLE] Risk level assigned by approval auto-review.
    pub enum GuardianRiskLevel {
        Low = "low",
        Medium = "medium",
        High = "high",
        Critical = "critical",
    }
}
