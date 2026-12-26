//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginAvailability.ts

crate::string_enum! {
    pub enum PluginAvailability {
        Available = "AVAILABLE",
        DisabledByAdmin = "DISABLED_BY_ADMIN",
    }
}
