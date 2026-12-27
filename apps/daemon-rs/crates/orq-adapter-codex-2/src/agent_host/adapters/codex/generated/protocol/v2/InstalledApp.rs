//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/InstalledApp.ts
use serde::{Deserialize, Serialize};

/// Installed connector runtime state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstalledApp {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub id: String,
    /// Best-effort name carried by the runtime tool catalog. Canonical app metadata remains owned
    /// by `app/read`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub runtime_name: Option<String>,
    /// Effective enabled state after applying global, workspace, local, and managed configuration
    /// at read time.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub enabled: bool,
    /// Whether the connector is enabled and has a non-synthetic, model-visible tool allowed by
    /// effective MCP and app/tool policy in the committed runtime snapshot.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub callable: bool,
}
