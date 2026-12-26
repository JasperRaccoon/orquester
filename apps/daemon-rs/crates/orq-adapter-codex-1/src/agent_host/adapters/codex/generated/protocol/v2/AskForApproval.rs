//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AskForApproval.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AskForApproval {
    #[serde(rename = "untrusted")]
    Untrusted,
    #[serde(rename = "on-request")]
    OnRequest,
    #[serde(rename = "granular")]
    Granular {
        #[serde(default)]
        sandbox_approval: bool,
        #[serde(default)]
        rules: bool,
        #[serde(default)]
        skill_approval: bool,
        #[serde(default)]
        request_permissions: bool,
        #[serde(default)]
        mcp_elicitations: bool,
    },
    #[serde(rename = "never")]
    Never,
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for AskForApproval {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
