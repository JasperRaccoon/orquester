//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollaborationModeListResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::CollaborationModeMask;

/// EXPERIMENTAL - collaboration mode presets response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollaborationModeListResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<CollaborationModeMask>,
}
