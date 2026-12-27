//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppToolSummary.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - metadata returned by app/read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppToolSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub disabled_reason: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_read_only: bool,
}
