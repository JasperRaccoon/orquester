//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MigrationDetails.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{CommandMigration, HookMigration, McpServerMigration, PluginsMigration, SessionMigration, SkillMigration, SubagentMigration};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MigrationDetails {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugins: Vec<PluginsMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub skills: Vec<SkillMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sessions: Vec<SessionMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub mcp_servers: Vec<McpServerMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hooks: Vec<HookMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub subagents: Vec<SubagentMigration>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub commands: Vec<CommandMigration>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub memory: Option<Vec<String>>,
}
