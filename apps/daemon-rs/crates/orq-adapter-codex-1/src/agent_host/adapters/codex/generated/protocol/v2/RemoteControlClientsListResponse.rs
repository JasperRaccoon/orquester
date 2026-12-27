//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlClientsListResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::RemoteControlClient;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlClientsListResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub data: Vec<RemoteControlClient>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub next_cursor: Option<String>,
}
