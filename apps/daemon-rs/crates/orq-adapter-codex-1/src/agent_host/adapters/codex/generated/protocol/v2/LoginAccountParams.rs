//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/LoginAccountParams.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::LoginAppBrand;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum LoginAccountParams {
    #[serde(rename = "apiKey")]
    ApiKey {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        api_key: String,
    },
    #[serde(rename = "chatgpt")]
    Chatgpt {
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        codex_streamlined_login: Option<bool>,
        #[serde(default, deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
        use_hosted_login_success_page: Option<bool>,
        #[serde(default, deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
        app_brand: Option<Option<LoginAppBrand>>,
    },
    #[serde(rename = "chatgptDeviceCode")]
    ChatgptDeviceCode,
    #[serde(rename = "chatgptAuthTokens")]
    ChatgptAuthTokens {
        /// Access token (JWT) supplied by the client.
        /// This token is used for backend API requests and email extraction.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        access_token: String,
        /// Workspace/account identifier supplied by the client.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        chatgpt_account_id: String,
        /// Optional plan type supplied by the client.
        ///
        /// When `null`, Codex attempts to derive the plan type from access-token
        /// claims. If unavailable, the plan defaults to `unknown`.
        #[serde(default, deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
        chatgpt_plan_type: Option<Option<String>>,
    },
    #[serde(rename = "amazonBedrock")]
    AmazonBedrock {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        api_key: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        region: String,
    },
    #[serde(rename = "amazonBedrockAccessKeys")]
    AmazonBedrockAccessKeys {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        access_key_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        secret_access_key: String,
        #[serde(default, deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
        session_token: Option<Option<String>>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        region: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for LoginAccountParams {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
