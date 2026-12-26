//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileChangeApprovalDecision.ts

crate::string_enum! {
    pub enum FileChangeApprovalDecision {
        Accept = "accept",
        AcceptForSession = "acceptForSession",
        Decline = "decline",
        Cancel = "cancel",
    }
}
