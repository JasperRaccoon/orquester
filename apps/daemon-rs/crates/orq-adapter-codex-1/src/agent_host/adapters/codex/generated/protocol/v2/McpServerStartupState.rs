//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerStartupState.ts

crate::string_enum! {
    pub enum McpServerStartupState {
        Starting = "starting",
        Ready = "ready",
        Failed = "failed",
        Cancelled = "cancelled",
    }
}
