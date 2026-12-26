//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchScope.ts

crate::string_enum! {
    pub enum PluginSearchScope {
        Global = "global",
        Workspace = "workspace",
        Personal = "personal",
    }
}
