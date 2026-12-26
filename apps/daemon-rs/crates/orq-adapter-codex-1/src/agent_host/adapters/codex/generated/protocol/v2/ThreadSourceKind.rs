//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSourceKind.ts

crate::string_enum! {
    pub enum ThreadSourceKind {
        Cli = "cli",
        Vscode = "vscode",
        Exec = "exec",
        AppServer = "appServer",
        SubAgent = "subAgent",
        SubAgentReview = "subAgentReview",
        SubAgentCompact = "subAgentCompact",
        SubAgentThreadSpawn = "subAgentThreadSpawn",
        SubAgentOther = "subAgentOther",
        Unknown = "unknown",
    }
}
