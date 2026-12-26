//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SubAgentActivityKind.ts

crate::string_enum! {
    pub enum SubAgentActivityKind {
        Started = "started",
        Interacted = "interacted",
        Interrupted = "interrupted",
        Completed = "completed",
    }
}
