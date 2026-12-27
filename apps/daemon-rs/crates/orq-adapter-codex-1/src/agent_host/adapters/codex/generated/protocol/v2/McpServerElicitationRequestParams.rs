//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpServerElicitationRequestParams.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::McpElicitationSchema;

/// The members of `McpServerElicitationRequestParams` that go with its `mode`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all_fields = "camelCase")]
pub enum McpServerElicitationRequestParamsMode {
    #[serde(rename = "openai/userVerification")]
    OpenaiUserVerification {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        title: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        description: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        challenge: String,
    },
    #[serde(rename = "form")]
    Form {
        #[serde(rename = "_meta", default)]
        _meta: Option<JsonValue>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        message: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        requested_schema: McpElicitationSchema,
    },
    #[serde(rename = "openai/form")]
    OpenaiSlashForm {
        #[serde(rename = "_meta", default)]
        _meta: Option<JsonValue>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        message: String,
        #[serde(default)]
        requested_schema: JsonValue,
    },
    #[serde(rename = "openaiForm")]
    OpenaiForm {
        #[serde(rename = "_meta", default)]
        _meta: Option<JsonValue>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        message: String,
        #[serde(default)]
        requested_schema: JsonValue,
    },
    #[serde(rename = "url")]
    Url {
        #[serde(rename = "_meta", default)]
        _meta: Option<JsonValue>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        message: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        url: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        elicitation_id: String,
    },
    /// A `mode` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for McpServerElicitationRequestParamsMode {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerElicitationRequestParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    /// Active Codex turn when this elicitation was observed, if app-server could correlate one.
    ///
    /// This is nullable because MCP models elicitation as a standalone server-to-client request
    /// identified by the MCP server request id. It may be triggered during a turn, but turn
    /// context is app-server correlation rather than part of the protocol identity of the
    /// elicitation itself.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub turn_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub server_name: String,
    #[serde(flatten)]
    pub mode: McpServerElicitationRequestParamsMode,
}
