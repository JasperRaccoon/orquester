//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ModeKind.ts

crate::string_enum! {
    /// Initial collaboration mode to use when the TUI starts.
    pub enum ModeKind {
        Plan = "plan",
        Default = "default",
    }
}
