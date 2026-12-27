//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSharePrincipalRole.ts

crate::string_enum! {
    pub enum PluginSharePrincipalRole {
        Reader = "reader",
        Editor = "editor",
        Owner = "owner",
    }
}
