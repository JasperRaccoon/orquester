//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppSummary.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - app metadata summary for plugin responses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub install_url: Option<String>,
    pub category: Option<String>,
}
