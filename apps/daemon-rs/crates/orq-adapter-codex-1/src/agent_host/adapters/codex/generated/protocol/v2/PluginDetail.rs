//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginDetail.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppSummary, AppTemplateSummary, PluginHookSummary, PluginSummary, ScheduledTaskSummary, SkillSummary};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginDetail {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub marketplace_path: Option<AbsolutePathBuf>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub summary: PluginSummary,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub share_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub skills: Vec<SkillSummary>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hooks: Vec<PluginHookSummary>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub apps: Vec<AppSummary>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub app_templates: Vec<AppTemplateSummary>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub mcp_servers: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub scheduled_tasks: Option<Vec<ScheduledTaskSummary>>,
}
