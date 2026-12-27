//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SandboxMode.ts

crate::string_enum! {
    pub enum SandboxMode {
        ReadOnly = "read-only",
        WorkspaceWrite = "workspace-write",
        DangerFullAccess = "danger-full-access",
    }
}
