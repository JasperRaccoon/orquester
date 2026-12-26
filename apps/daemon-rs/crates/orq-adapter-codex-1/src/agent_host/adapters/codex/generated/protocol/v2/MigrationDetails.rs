//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MigrationDetails.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{CommandMigration, HookMigration, McpServerMigration, PluginsMigration, SessionMigration, SkillMigration, SubagentMigration};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MigrationDetails {
    pub plugins: Vec<PluginsMigration>,
    pub skills: Vec<SkillMigration>,
    pub sessions: Vec<SessionMigration>,
    pub mcp_servers: Vec<McpServerMigration>,
    pub hooks: Vec<HookMigration>,
    pub subagents: Vec<SubagentMigration>,
    pub commands: Vec<CommandMigration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Vec<String>>,
}
