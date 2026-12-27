//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/BedrockSetupParams.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum BedrockSetupParams {
    #[serde(rename = "profile")]
    Profile {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        profile: String,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        region: String,
    },
    #[serde(rename = "environment")]
    Environment {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        region: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for BedrockSetupParams {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
