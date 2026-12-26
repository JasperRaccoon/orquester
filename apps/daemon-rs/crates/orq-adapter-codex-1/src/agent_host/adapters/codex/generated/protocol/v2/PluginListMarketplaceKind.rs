//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginListMarketplaceKind.ts

crate::string_enum! {
    pub enum PluginListMarketplaceKind {
        Local = "local",
        Vertical = "vertical",
        WorkspaceDirectory = "workspace-directory",
        SharedWithMe = "shared-with-me",
        CreatedByMeRemote = "created-by-me-remote",
    }
}
