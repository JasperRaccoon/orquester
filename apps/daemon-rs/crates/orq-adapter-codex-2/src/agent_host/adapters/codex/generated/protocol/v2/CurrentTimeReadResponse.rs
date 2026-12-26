//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CurrentTimeReadResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CurrentTimeReadResponse {
    /// Current time as whole Unix seconds.
    pub current_time_at: i64,
}
