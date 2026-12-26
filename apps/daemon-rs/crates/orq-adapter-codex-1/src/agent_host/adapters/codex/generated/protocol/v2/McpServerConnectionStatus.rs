//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerConnectionStatus.ts

crate::string_enum! {
    pub enum McpServerConnectionStatus {
        NotStarted = "notStarted",
        Starting = "starting",
        Connected = "connected",
        AuthenticationRequired = "authenticationRequired",
        Failed = "failed",
        Cancelled = "cancelled",
        Disabled = "disabled",
    }
}
