//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/AgentMessageInputContent.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AgentMessageInputContent {
    #[serde(rename = "input_text")]
    InputText {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    #[serde(rename = "encrypted_content")]
    EncryptedContent {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        encrypted_content: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for AgentMessageInputContent {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
