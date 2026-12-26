//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ImageGenerationFailure.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ImageGenerationFailure {
    #[serde(rename = "usageLimitExceeded")]
    UsageLimitExceeded {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        limit_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        resets_at: Option<i64>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ImageGenerationFailure {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
