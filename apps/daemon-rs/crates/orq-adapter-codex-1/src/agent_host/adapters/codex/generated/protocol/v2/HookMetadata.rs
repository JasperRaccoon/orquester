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
        #[serde(default)]
        command: String,
        #[serde(default)]
        r#async: bool,
    },
    #[serde(rename = "mcpTool")]
    McpTool {
        #[serde(default)]
        server: String,
        #[serde(default)]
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
    pub key: String,
    pub event_name: HookEventName,
    pub matcher: Option<String>,
    pub timeout_sec: i64,
    pub status_message: Option<String>,
    /// Configured `additionalContext` spill threshold.
    /// `null` uses 2,500 tokens; `0` disables spilling.
    pub additional_context_limit: Option<i64>,
    pub source_path: AbsolutePathBuf,
    pub source: HookSource,
    pub plugin_id: Option<String>,
    pub display_order: i64,
    pub enabled: bool,
    pub is_managed: bool,
    pub current_hash: String,
    pub trust_status: HookTrustStatus,
    #[serde(flatten)]
    pub handler_type: HookMetadataHandlerType,
}
