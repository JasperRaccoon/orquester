//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInstallPolicySource.ts

crate::string_enum! {
    pub enum PluginInstallPolicySource {
        WorkspaceSetting = "WORKSPACE_SETTING",
        ImplicitCanonicalApp = "IMPLICIT_CANONICAL_APP",
    }
}
