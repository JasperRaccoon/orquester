//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AnalyticsConfig.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: Option<bool>,
    /// Every other key.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}
