//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/WebSearchLocation.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchLocation {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub country: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub region: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub city: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub timezone: Option<String>,
}
