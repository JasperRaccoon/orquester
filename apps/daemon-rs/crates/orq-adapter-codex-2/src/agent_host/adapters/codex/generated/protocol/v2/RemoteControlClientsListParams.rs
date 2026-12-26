//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlClientsListParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::RemoteControlClientsListOrder;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlClientsListParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub environment_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub order: Option<Option<RemoteControlClientsListOrder>>,
}
