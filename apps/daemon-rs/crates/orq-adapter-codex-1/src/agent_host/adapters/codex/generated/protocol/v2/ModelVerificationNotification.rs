//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelVerificationNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ModelVerification;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelVerificationNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub verifications: Vec<ModelVerification>,
}
