//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolCallStatus.ts

crate::string_enum! {
    pub enum DynamicToolCallStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
    }
}
