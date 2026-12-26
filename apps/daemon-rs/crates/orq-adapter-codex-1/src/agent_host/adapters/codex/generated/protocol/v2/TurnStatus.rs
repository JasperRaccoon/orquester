//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnStatus.ts

crate::string_enum! {
    pub enum TurnStatus {
        Completed = "completed",
        Interrupted = "interrupted",
        Failed = "failed",
        InProgress = "inProgress",
    }
}
