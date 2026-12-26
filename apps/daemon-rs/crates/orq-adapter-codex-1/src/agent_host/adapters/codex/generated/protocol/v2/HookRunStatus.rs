//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookRunStatus.ts

crate::string_enum! {
    pub enum HookRunStatus {
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        Blocked = "blocked",
        Stopped = "stopped",
    }
}
