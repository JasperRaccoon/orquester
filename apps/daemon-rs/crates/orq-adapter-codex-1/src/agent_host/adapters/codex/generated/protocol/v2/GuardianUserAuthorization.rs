//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GuardianUserAuthorization.ts

crate::string_enum! {
    /// [UNSTABLE] Authorization level assigned by approval auto-review.
    pub enum GuardianUserAuthorization {
        Unknown = "unknown",
        Low = "low",
        Medium = "medium",
        High = "high",
    }
}
