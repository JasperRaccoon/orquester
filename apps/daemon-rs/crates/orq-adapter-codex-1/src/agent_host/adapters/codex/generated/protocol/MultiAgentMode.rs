//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/MultiAgentMode.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

/// Controls the effective multi-agent delegation instructions for a turn. `custom` means the
/// configured mode hint defines the policy instead of a built-in policy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MultiAgentMode {
    #[serde(rename = "custom")]
    Custom(String),
    #[serde(rename = "explicitRequestOnly")]
    ExplicitRequestOnly,
    #[serde(rename = "proactive")]
    Proactive,
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for MultiAgentMode {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
