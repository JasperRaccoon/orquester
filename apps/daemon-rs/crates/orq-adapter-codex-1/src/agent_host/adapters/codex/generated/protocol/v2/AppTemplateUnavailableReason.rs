//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppTemplateUnavailableReason.ts

crate::string_enum! {
    pub enum AppTemplateUnavailableReason {
        NotConfiguredForWorkspace = "NOT_CONFIGURED_FOR_WORKSPACE",
        NoActiveWorkspace = "NO_ACTIVE_WORKSPACE",
    }
}
