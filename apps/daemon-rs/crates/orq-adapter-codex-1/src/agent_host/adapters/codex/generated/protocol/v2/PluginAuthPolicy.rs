//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginAuthPolicy.ts

crate::string_enum! {
    pub enum PluginAuthPolicy {
        OnInstall = "ON_INSTALL",
        OnUse = "ON_USE",
    }
}
