//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WindowsSandboxReadiness.ts

crate::string_enum! {
    pub enum WindowsSandboxReadiness {
        Ready = "ready",
        NotConfigured = "notConfigured",
        UpdateRequired = "updateRequired",
    }
}
