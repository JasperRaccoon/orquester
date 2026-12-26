//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollabAgentStatus.ts

crate::string_enum! {
    pub enum CollabAgentStatus {
        PendingInit = "pendingInit",
        Running = "running",
        Interrupted = "interrupted",
        Completed = "completed",
        Errored = "errored",
        Shutdown = "shutdown",
        NotFound = "notFound",
    }
}
