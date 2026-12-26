//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppSummary.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - app metadata summary for plugin responses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub install_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub category: Option<String>,
}
