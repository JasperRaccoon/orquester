//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CreditsSnapshot.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreditsSnapshot {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub has_credits: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub unlimited: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub balance: Option<String>,
}
