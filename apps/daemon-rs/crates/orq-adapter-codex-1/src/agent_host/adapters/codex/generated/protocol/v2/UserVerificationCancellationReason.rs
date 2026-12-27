//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationCancellationReason.ts

crate::string_enum! {
    pub enum UserVerificationCancellationReason {
        UserCancelled = "userCancelled",
        Interrupted = "interrupted",
    }
}
