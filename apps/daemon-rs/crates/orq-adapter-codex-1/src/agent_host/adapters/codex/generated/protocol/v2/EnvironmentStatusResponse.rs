//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentStatusResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::EnvironmentStatusKind;

/// Current status for the requested environment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentStatusResponse {
    /// Current status observed without starting or recovering the environment.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: EnvironmentStatusKind,
    /// Human-readable detail for `disconnected` and `unknown`; omitted for other statuses.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
