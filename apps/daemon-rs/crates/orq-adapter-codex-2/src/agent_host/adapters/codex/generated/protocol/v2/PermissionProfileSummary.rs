//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PermissionProfileSummary.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionProfileSummary {
    /// Available permission profile identifier.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub id: String,
    /// Optional user-facing description for display in clients.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub description: Option<String>,
    /// Whether the effective requirements allow selecting this profile.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub allowed: bool,
}
