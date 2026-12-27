//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConsumeAccountRateLimitResetCreditOutcome.ts

crate::string_enum! {
    pub enum ConsumeAccountRateLimitResetCreditOutcome {
        Reset = "reset",
        NothingToReset = "nothingToReset",
        NoCredit = "noCredit",
        AlreadyRedeemed = "alreadyRedeemed",
    }
}
