//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRevertParams.ts
use serde::{Deserialize, Serialize};

/// Replace a paginated thread's durable history with the prefix before one turn.
///
/// This only changes persisted conversation history. It does not revert local file changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRevertParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Turn excluded from the replacement history, together with every later turn.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub before_turn_id: String,
}
