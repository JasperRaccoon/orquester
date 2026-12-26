//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExperimentalFeatureStage.ts

crate::string_enum! {
    pub enum ExperimentalFeatureStage {
        Beta = "beta",
        UnderDevelopment = "underDevelopment",
        Stable = "stable",
        Deprecated = "deprecated",
        Removed = "removed",
    }
}
