//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ResponseUsageMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

/// Usage metadata reported for one upstream response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponseUsageMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub amount: Option<String>,
    pub metadata: Option<JsonValue>,
}
