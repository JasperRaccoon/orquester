//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadIncrementElicitationResponse.ts
use serde::{Deserialize, Serialize};

/// Response for `thread/increment_elicitation`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadIncrementElicitationResponse {
    /// Current out-of-band elicitation count after the increment.
    pub count: i64,
    /// Whether timeout accounting is paused after applying the increment.
    pub paused: bool,
}
