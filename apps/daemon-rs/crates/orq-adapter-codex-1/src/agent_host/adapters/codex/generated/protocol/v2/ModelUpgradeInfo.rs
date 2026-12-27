//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelUpgradeInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelUpgradeInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub upgrade_copy: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_link: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub migration_markdown: Option<String>,
    /// Informational Unix timestamp for this upgrade's scheduled retirement, if known.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub retirement_at: Option<i64>,
}
