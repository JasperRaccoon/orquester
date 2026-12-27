//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginReconcileChangedPlugin.ts
use serde::{Deserialize, Serialize};

/// Runtime categories affected by this change, not just capabilities currently present.
/// Flags describe declarations before runtime policy filtering. Updates OR the old and new
/// bundle flags; enablement changes and cached reinstalls use the cached bundle; removals retain
/// the old bundle's flags.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginReconcileChangedPlugin {
    /// Local plugin ID (`name@marketplace`), matching `PluginSummary.id`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub has_mcps: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub has_apps: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub has_hooks: bool,
    /// Whether either bundle declares skill roots; not a validated inventory of enabled skills.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub has_skills: bool,
}
