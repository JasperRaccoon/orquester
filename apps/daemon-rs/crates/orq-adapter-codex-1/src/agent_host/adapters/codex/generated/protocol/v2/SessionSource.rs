//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SessionSource.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::SubAgentSource;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SessionSource {
    #[serde(rename = "cli")]
    Cli,
    #[serde(rename = "vscode")]
    Vscode,
    #[serde(rename = "exec")]
    Exec,
    #[serde(rename = "appServer")]
    AppServer,
    #[serde(rename = "custom")]
    Custom(String),
    #[serde(rename = "subAgent")]
    SubAgent(SubAgentSource),
    #[serde(rename = "unknown")]
    Unknown,
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for SessionSource {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
