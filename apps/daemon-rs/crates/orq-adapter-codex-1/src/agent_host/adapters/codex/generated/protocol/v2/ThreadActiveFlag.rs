//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadActiveFlag.ts

crate::string_enum! {
    pub enum ThreadActiveFlag {
        WaitingOnApproval = "waitingOnApproval",
        WaitingOnUserInput = "waitingOnUserInput",
    }
}
