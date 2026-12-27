//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigMigrationItemType.ts

crate::string_enum! {
    pub enum ExternalAgentConfigMigrationItemType {
        AgentsMd = "AGENTS_MD",
        Config = "CONFIG",
        Skills = "SKILLS",
        Plugins = "PLUGINS",
        McpServerConfig = "MCP_SERVER_CONFIG",
        Subagents = "SUBAGENTS",
        Hooks = "HOOKS",
        Commands = "COMMANDS",
        Memory = "MEMORY",
        Sessions = "SESSIONS",
    }
}
