//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnPlanStepStatus.ts

crate::string_enum! {
    pub enum TurnPlanStepStatus {
        Pending = "pending",
        InProgress = "inProgress",
        Completed = "completed",
    }
}
