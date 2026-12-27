//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecOutputStream.ts

crate::string_enum! {
    /// Stream label for `command/exec/outputDelta` notifications.
    pub enum CommandExecOutputStream {
        Stdout = "stdout",
        Stderr = "stderr",
    }
}
