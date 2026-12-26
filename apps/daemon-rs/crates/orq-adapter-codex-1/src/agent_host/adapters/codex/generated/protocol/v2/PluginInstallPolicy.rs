//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInstallPolicy.ts

crate::string_enum! {
    pub enum PluginInstallPolicy {
        NotAvailable = "NOT_AVAILABLE",
        Available = "AVAILABLE",
        InstalledByDefault = "INSTALLED_BY_DEFAULT",
    }
}
