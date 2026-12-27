//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionMoveParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for moving a thread within a server-owned section ordering.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSectionMoveParams {
    /// Thread to move into, within, or out of a section.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Destination section, or `null` to remove the thread from its section.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub section_id: Option<String>,
    /// Existing thread to insert before; omission or null appends to the section.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub before_thread_id: Option<Option<String>>,
}
