//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/DynamicToolCallOutputContentItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum DynamicToolCallOutputContentItem {
    #[serde(rename = "inputText")]
    InputText {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    #[serde(rename = "inputImage")]
    InputImage {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        image_url: String,
    },
    #[serde(rename = "inputAudio")]
    InputAudio {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        audio_url: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for DynamicToolCallOutputContentItem {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
