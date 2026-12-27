//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AutoReviewRequirements.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoReviewRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub required_on_models: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub ignore_rules: Option<Vec<String>>,
}
