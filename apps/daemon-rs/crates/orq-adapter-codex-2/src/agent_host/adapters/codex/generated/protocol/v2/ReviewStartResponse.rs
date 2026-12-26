//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ReviewStartResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::Turn;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewStartResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn: Turn,
    /// Identifies the thread where the review runs.
    ///
    /// For inline reviews, this is the original thread id.
    /// For detached reviews, this is the id of the new review thread.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub review_thread_id: String,
}
