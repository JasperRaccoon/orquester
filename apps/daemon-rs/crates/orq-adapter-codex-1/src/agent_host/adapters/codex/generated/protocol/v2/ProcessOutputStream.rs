//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessOutputStream.ts

crate::string_enum! {
    /// Stream label for `process/outputDelta` notifications.
    pub enum ProcessOutputStream {
        Stdout = "stdout",
        Stderr = "stderr",
    }
}
