//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecutionSource.ts

crate::string_enum! {
    pub enum CommandExecutionSource {
        Agent = "agent",
        UserShell = "userShell",
        UnifiedExecStartup = "unifiedExecStartup",
        UnifiedExecInteraction = "unifiedExecInteraction",
    }
}
