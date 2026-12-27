//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/LoginAccountResponse.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum LoginAccountResponse {
    #[serde(rename = "apiKey")]
    ApiKey,
    #[serde(rename = "chatgpt")]
    Chatgpt {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        login_id: String,
        /// URL the client should open in a browser to initiate the OAuth flow.
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        auth_url: String,
    },
    #[serde(rename = "chatgptDeviceCode")]
    ChatgptDeviceCode {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        login_id: String,
        /// URL the client should open in a browser to complete device code authorization.
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        verification_url: String,
        /// One-time code the user must enter after signing in.
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        user_code: String,
    },
    #[serde(rename = "chatgptAuthTokens")]
    ChatgptAuthTokens,
    #[serde(rename = "amazonBedrock")]
    AmazonBedrock,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for LoginAccountResponse {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
