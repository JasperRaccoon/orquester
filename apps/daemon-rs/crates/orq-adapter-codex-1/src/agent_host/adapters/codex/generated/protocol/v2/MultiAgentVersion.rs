//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MultiAgentVersion.ts

crate::string_enum! {
    /// Multi-agent runtime supported by a model.
    pub enum MultiAgentVersion {
        Disabled = "disabled",
        V1 = "v1",
        V2 = "v2",
    }
}
