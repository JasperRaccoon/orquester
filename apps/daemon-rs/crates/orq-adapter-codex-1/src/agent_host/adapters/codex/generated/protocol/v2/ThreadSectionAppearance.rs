//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionAppearance.ts
use serde::{Deserialize, Serialize};

/// Extensible visual presentation for a custom thread section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSectionAppearance {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub color: Option<String>,
}
