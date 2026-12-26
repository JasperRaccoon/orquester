//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/FunctionCallOutputContentItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::ImageDetail;

/// Responses API compatible content items that can be returned by a tool call.
/// This is a subset of ContentItem with the types we support as function call outputs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FunctionCallOutputContentItem {
    #[serde(rename = "input_text")]
    InputText {
        #[serde(default)]
        text: String,
    },
    #[serde(rename = "input_image")]
    InputImage {
        #[serde(default)]
        image_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
    },
    #[serde(rename = "input_audio")]
    InputAudio {
        #[serde(default)]
        audio_url: String,
    },
    #[serde(rename = "encrypted_content")]
    EncryptedContent {
        #[serde(default)]
        encrypted_content: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for FunctionCallOutputContentItem {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
