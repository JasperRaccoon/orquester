//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelReroutedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ModelRerouteReason;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelReroutedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub from_model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub to_model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: ModelRerouteReason,
}
