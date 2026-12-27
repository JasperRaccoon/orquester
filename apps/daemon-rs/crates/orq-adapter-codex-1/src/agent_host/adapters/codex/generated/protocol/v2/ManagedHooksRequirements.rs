//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ManagedHooksRequirements.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ConfiguredHookMatcherGroup;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ManagedHooksRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub managed_dir: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub windows_managed_dir: Option<String>,
    #[serde(rename = "PreToolUse", deserialize_with = "crate::lenient::field")]
    pub pre_tool_use: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "PermissionRequest", deserialize_with = "crate::lenient::field")]
    pub permission_request: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "PostToolUse", deserialize_with = "crate::lenient::field")]
    pub post_tool_use: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "PreCompact", deserialize_with = "crate::lenient::field")]
    pub pre_compact: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "PostCompact", deserialize_with = "crate::lenient::field")]
    pub post_compact: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "SessionStart", deserialize_with = "crate::lenient::field")]
    pub session_start: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "SessionEnd", deserialize_with = "crate::lenient::field")]
    pub session_end: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "UserPromptSubmit", deserialize_with = "crate::lenient::field")]
    pub user_prompt_submit: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "SubagentStart", deserialize_with = "crate::lenient::field")]
    pub subagent_start: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "SubagentStop", deserialize_with = "crate::lenient::field")]
    pub subagent_stop: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "Stop", deserialize_with = "crate::lenient::field")]
    pub stop: Vec<ConfiguredHookMatcherGroup>,
    #[serde(rename = "Interrupt", deserialize_with = "crate::lenient::field")]
    pub interrupt: Vec<ConfiguredHookMatcherGroup>,
}
