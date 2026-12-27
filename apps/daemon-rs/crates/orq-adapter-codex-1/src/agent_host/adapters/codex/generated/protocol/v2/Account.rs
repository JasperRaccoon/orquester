//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Account.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::PlanType;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum Account {
    #[serde(rename = "apiKey")]
    ApiKey,
    #[serde(rename = "chatgpt")]
    Chatgpt {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        email: Option<String>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        plan_type: PlanType,
    },
    #[serde(rename = "amazonBedrock")]
    AmazonBedrock {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        uses_codex_managed_credentials: bool,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for Account {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
