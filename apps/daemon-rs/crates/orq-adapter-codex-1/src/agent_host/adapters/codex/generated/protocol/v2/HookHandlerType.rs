//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookHandlerType.ts

crate::string_enum! {
    pub enum HookHandlerType {
        Command = "command",
        McpTool = "mcpTool",
        Prompt = "prompt",
        Agent = "agent",
    }
}
