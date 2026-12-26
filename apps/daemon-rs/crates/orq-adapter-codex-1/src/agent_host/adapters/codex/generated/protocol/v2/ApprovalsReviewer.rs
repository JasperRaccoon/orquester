//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ApprovalsReviewer.ts

crate::string_enum! {
    /// Configures who approval requests are routed to for review. Examples
    /// include sandbox escapes, blocked network access, MCP approval prompts, and
    /// ARC escalations. Defaults to `user`. `auto_review` uses a carefully
    /// prompted subagent to gather relevant context and apply a risk-based
    /// decision framework before approving or denying the request.
    pub enum ApprovalsReviewer {
        User = "user",
        AutoReview = "auto_review",
        GuardianSubagent = "guardian_subagent",
    }
}
