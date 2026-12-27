//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PatchApplyStatus.ts

crate::string_enum! {
    pub enum PatchApplyStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
    }
}
