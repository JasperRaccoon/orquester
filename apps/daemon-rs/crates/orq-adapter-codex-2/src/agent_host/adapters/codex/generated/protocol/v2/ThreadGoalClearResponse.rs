//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadGoalClearResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadGoalClearResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub cleared: bool,
}
