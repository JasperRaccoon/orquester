//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ImageGenerationItem.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{AbsolutePathBuf, ImageGenerationFailure};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImageGenerationItem {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub revised_prompt: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub result: String,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub transparent_background: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub failure: Option<ImageGenerationFailure>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<AbsolutePathBuf>,
}
