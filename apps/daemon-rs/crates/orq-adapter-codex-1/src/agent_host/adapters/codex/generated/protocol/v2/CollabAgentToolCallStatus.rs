//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollabAgentToolCallStatus.ts

crate::string_enum! {
    pub enum CollabAgentToolCallStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Interrupted = "interrupted",
    }
}
