//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecutionStatus.ts

crate::string_enum! {
    pub enum CommandExecutionStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
    }
}
