//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpToolCallStatus.ts

crate::string_enum! {
    pub enum McpToolCallStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
    }
}
