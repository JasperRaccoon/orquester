//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RateLimitResetCreditStatus.ts

crate::string_enum! {
    pub enum RateLimitResetCreditStatus {
        Available = "available",
        Redeeming = "redeeming",
        Redeemed = "redeemed",
        Unknown = "unknown",
    }
}
