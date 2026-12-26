//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRollbackParams.ts
use serde::{Deserialize, Serialize};

/// DEPRECATED: `thread/rollback` will be removed soon.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRollbackParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// The number of turns to drop from the end of the thread. Must be >= 1.
    ///
    /// This only modifies the thread's history and does not revert local file changes
    /// that have been made by the agent. Clients are responsible for reverting these changes.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub num_turns: i64,
}
