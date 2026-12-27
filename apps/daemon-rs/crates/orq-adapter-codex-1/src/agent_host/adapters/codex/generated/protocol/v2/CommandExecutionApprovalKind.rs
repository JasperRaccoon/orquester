//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecutionApprovalKind.ts

crate::string_enum! {
    /// Distinguishes a command approval from input sent to an existing terminal.
    pub enum CommandExecutionApprovalKind {
        Command = "command",
        WriteStdin = "writeStdin",
    }
}
