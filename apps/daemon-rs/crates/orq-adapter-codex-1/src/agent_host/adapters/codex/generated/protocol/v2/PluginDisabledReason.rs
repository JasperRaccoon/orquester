//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginDisabledReason.ts

crate::string_enum! {
    pub enum PluginDisabledReason {
        DisabledByAdmin = "disabled_by_admin",
        PlanNotEligible = "plan_not_eligible",
        RequiredAppUnavailable = "required_app_unavailable",
        Unknown = "unknown",
    }
}
