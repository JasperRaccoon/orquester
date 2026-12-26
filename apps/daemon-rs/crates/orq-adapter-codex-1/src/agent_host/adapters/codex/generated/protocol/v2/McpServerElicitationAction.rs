//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerElicitationAction.ts

crate::string_enum! {
    pub enum McpServerElicitationAction {
        Accept = "accept",
        Decline = "decline",
        Cancel = "cancel",
    }
}
