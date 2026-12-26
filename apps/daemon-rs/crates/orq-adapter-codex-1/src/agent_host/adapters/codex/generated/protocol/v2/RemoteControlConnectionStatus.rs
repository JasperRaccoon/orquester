//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlConnectionStatus.ts

crate::string_enum! {
    pub enum RemoteControlConnectionStatus {
        Disabled = "disabled",
        Connecting = "connecting",
        Connected = "connected",
        Errored = "errored",
    }
}
