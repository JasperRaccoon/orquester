//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ContentItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::ImageDetail;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentItem {
    #[serde(rename = "input_text")]
    InputText {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    #[serde(rename = "input_image")]
    InputImage {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        image_url: String,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
    },
    #[serde(rename = "input_audio")]
    InputAudio {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        audio_url: String,
    },
    #[serde(rename = "output_text")]
    OutputText {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ContentItem {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
