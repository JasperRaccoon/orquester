//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnSettingsUpdateResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::TurnSettingsUpdateStatus;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnSettingsUpdateResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: TurnSettingsUpdateStatus,
}
