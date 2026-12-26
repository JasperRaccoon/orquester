//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Project.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ProjectRoot;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Project {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub roots: Vec<ProjectRoot>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub metadata: IndexMap<String, String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub position: i64,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub created_at: i64,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub updated_at: i64,
    /// Newest non-archived member thread's recency, in Unix seconds; null when none exist.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub recency_at: Option<i64>,
}
