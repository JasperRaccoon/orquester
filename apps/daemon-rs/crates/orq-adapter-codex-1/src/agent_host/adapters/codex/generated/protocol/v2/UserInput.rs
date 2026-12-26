//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserInput.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::ImageDetail;
use crate::agent_host::adapters::codex::generated::protocol::v2::TextElement;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum UserInput {
    #[serde(rename = "text")]
    Text {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
        /// UI-defined spans within `text` used to render or persist special elements.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text_elements: Vec<TextElement>,
    },
    #[serde(rename = "image")]
    Image {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        url: String,
    },
    #[serde(rename = "localImage")]
    LocalImage {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    #[serde(rename = "audio")]
    Audio {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        url: String,
    },
    #[serde(rename = "localAudio")]
    LocalAudio {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    #[serde(rename = "skill")]
    Skill {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    #[serde(rename = "mention")]
    Mention {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        path: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for UserInput {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
