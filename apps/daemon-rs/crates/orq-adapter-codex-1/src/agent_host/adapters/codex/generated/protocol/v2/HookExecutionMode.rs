//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookExecutionMode.ts

crate::string_enum! {
    pub enum HookExecutionMode {
        Sync = "sync",
        Async = "async",
    }
}
