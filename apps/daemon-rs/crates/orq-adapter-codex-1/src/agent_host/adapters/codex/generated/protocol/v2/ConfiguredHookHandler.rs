//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfiguredHookHandler.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ConfiguredHookHandler {
    #[serde(rename = "command")]
    Command {
        #[serde(default)]
        command: String,
        command_windows: Option<String>,
        timeout_sec: Option<i64>,
        #[serde(default)]
        r#async: bool,
        status_message: Option<String>,
        /// Approximate token threshold for spilling this hook's `additionalContext` to disk.
        /// `null` uses 2,500 tokens; `0` disables spilling for this hook. The threshold is
        /// evaluated against the original context; a spilled preview also includes recovery
        /// metadata.
        additional_context_limit: Option<i64>,
    },
    #[serde(rename = "mcp_tool")]
    McpTool {
        #[serde(default)]
        server: String,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        input: IndexMap<String, JsonValue>,
        timeout_sec: Option<i64>,
        status_message: Option<String>,
    },
    #[serde(rename = "prompt")]
    Prompt,
    #[serde(rename = "agent")]
    Agent,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ConfiguredHookHandler {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
