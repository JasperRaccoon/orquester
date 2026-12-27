//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentStatusKind.ts

crate::string_enum! {
    /// Current status observed by app-server without starting or recovering an environment.
    ///
    /// For a currently ready remote environment, app-server asks the existing
    /// exec-server connection for `environment/status` without allowing recovery.
    pub enum EnvironmentStatusKind {
        Ready = "ready",
        Pending = "pending",
        Disconnected = "disconnected",
        Unknown = "unknown",
    }
}
