//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppToolSummary.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - metadata returned by app/read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppToolSummary {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub is_enabled: bool,
    pub disabled_reason: Option<String>,
    pub is_read_only: bool,
}
