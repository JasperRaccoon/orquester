//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CurrentTimeReadParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CurrentTimeReadParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
}
