//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookOutputEntryKind.ts

crate::string_enum! {
    pub enum HookOutputEntryKind {
        Warning = "warning",
        Stop = "stop",
        Feedback = "feedback",
        Context = "context",
        Error = "error",
    }
}
