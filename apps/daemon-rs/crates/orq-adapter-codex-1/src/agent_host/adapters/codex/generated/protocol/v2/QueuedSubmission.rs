//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/QueuedSubmission.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::UserInput;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QueuedSubmission {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub input: Vec<UserInput>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub client_user_message_id: String,
}
