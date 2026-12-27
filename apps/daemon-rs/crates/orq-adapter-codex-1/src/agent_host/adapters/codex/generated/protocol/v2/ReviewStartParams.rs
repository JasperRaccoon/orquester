//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ReviewStartParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ReviewDelivery, ReviewTarget};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewStartParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub target: ReviewTarget,
    /// Where to run the review: inline (default) on the current thread or
    /// detached on a new thread (returned in `reviewThreadId`).
    /// Detached delivery is deprecated and emits `deprecationNotice`.
    /// Use `thread/start` followed by an inline review for a separate review thread.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Option<ReviewDelivery>>,
}
