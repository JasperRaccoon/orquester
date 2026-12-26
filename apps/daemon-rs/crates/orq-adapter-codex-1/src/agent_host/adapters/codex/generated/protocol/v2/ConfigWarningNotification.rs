//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigWarningNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::TextRange;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigWarningNotification {
    /// Concise summary of the warning.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub summary: String,
    /// Optional extra guidance or error details.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub details: Option<String>,
    /// Optional path to the config file that triggered the warning.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Optional range for the error location inside the config file.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub range: Option<TextRange>,
}
