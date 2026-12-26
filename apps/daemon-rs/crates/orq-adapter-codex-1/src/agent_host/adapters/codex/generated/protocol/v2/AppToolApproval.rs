//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppToolApproval.ts

crate::string_enum! {
    pub enum AppToolApproval {
        Auto = "auto",
        Prompt = "prompt",
        Writes = "writes",
        Approve = "approve",
    }
}
