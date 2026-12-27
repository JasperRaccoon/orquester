//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadIncrementElicitationParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for `thread/increment_elicitation`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadIncrementElicitationParams {
    /// Thread whose out-of-band elicitation counter should be incremented.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
}
