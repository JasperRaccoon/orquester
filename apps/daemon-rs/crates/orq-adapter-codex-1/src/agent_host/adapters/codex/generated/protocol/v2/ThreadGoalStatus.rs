//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadGoalStatus.ts

crate::string_enum! {
    pub enum ThreadGoalStatus {
        Active = "active",
        Paused = "paused",
        Blocked = "blocked",
        UsageLimited = "usageLimited",
        BudgetLimited = "budgetLimited",
        Complete = "complete",
    }
}
