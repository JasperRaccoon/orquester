//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRevertParams.ts
use serde::{Deserialize, Serialize};

/// Replace a paginated thread's durable history with the prefix before one turn.
///
/// This only changes persisted conversation history. It does not revert local file changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRevertParams {
    pub thread_id: String,
    /// Turn excluded from the replacement history, together with every later turn.
    pub before_turn_id: String,
}
