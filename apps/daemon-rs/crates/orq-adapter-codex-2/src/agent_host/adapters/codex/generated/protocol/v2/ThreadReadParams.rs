//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadReadParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadReadParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// When true, include turns and their items from rollout history.
    /// Full-history hydration is deprecated for paginated threads; prefer a
    /// metadata-only read and page with `thread/turns/list` and
    /// `thread/items/list`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub include_turns: Option<bool>,
}
