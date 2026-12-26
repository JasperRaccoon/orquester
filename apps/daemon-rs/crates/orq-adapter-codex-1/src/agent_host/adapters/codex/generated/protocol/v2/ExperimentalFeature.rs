//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExperimentalFeature.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExperimentalFeatureStage;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExperimentalFeature {
    /// Stable key used in config.toml and CLI flag toggles.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Lifecycle stage of this feature flag.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub stage: ExperimentalFeatureStage,
    /// User-facing display name shown in the experimental features UI.
    /// Null when this feature is not in beta.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_name: Option<String>,
    /// Short summary describing what the feature does.
    /// Null when this feature is not in beta.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    /// Announcement copy shown to users when the feature is introduced.
    /// Null when this feature is not in beta.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub announcement: Option<String>,
    /// Whether this feature is currently enabled in the loaded config.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    /// Whether this feature is enabled by default.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_enabled: bool,
}
