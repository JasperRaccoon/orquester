//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookMetadata.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{HookEventName, HookSource, HookTrustStatus};

/// The members of `HookMetadata` that go with its `handlerType`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "handlerType")]
pub enum HookMetadataHandlerType {
    #[serde(rename = "command")]
    Command {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        command: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        r#async: bool,
    },
    #[serde(rename = "mcpTool")]
    McpTool {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        server: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        tool: String,
    },
    #[serde(rename = "prompt")]
    Prompt,
    #[serde(rename = "agent")]
    Agent,
    /// A `handlerType` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for HookMetadataHandlerType {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub key: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub event_name: HookEventName,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub matcher: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub timeout_sec: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status_message: Option<String>,
    /// Configured `additionalContext` spill threshold.
    /// `null` uses 2,500 tokens; `0` disables spilling.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub additional_context_limit: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source_path: AbsolutePathBuf,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: HookSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_order: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_managed: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub current_hash: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub trust_status: HookTrustStatus,
    #[serde(flatten)]
    pub handler_type: HookMetadataHandlerType,
}
