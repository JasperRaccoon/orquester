//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlStatusReadResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::RemoteControlConnectionStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlStatusReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub status: RemoteControlConnectionStatus,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub server_name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub installation_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub environment_id: Option<String>,
}
