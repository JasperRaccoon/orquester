//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlStatusChangedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::RemoteControlConnectionStatus;

/// Current remote-control connection status and remote identity exposed to clients.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlStatusChangedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: RemoteControlConnectionStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub server_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub installation_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub environment_id: Option<String>,
}
