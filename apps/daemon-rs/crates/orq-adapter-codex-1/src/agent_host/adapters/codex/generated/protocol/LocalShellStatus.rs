//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/LocalShellStatus.ts

crate::string_enum! {
    pub enum LocalShellStatus {
        Completed = "completed",
        InProgress = "in_progress",
        Incomplete = "incomplete",
    }
}
