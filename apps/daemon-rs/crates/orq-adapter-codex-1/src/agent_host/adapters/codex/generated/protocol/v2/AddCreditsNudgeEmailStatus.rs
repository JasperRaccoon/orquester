//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AddCreditsNudgeEmailStatus.ts

crate::string_enum! {
    pub enum AddCreditsNudgeEmailStatus {
        Sent = "sent",
        CooldownActive = "cooldown_active",
    }
}
