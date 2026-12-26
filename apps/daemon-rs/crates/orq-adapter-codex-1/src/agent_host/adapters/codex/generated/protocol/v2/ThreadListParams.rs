//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadListParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{SortDirection, ThreadSortKey, ThreadSourceKind};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ThreadListParamsCwd {
    String(String),
    Array(Vec<String>),
}
impl Default for ThreadListParamsCwd {
    fn default() -> Self {
        Self::String(String::new())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadListParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional page size; defaults to a reasonable server-side value.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Optional sort key; defaults to created_at.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sort_key: Option<Option<ThreadSortKey>>,
    /// Optional sort direction; defaults to descending (newest first).
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<Option<SortDirection>>,
    /// Optional provider filter; when set, only sessions recorded under these
    /// providers are returned. When present but empty, includes all providers.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model_providers: Option<Option<Vec<String>>>,
    /// Optional source filter; when set, only sessions from these source kinds
    /// are returned. When omitted or empty, defaults to interactive sources.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub source_kinds: Option<Option<Vec<ThreadSourceKind>>>,
    /// Optional originator allowlist, matching any supplied value exactly.
    /// Supported by hosted backends only; the local app-server rejects a nonempty list.
    /// Omitted or empty lists leave originators unrestricted.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub originators: Option<Option<Vec<String>>>,
    /// Optional archived filter; when set to true, only archived threads are returned.
    /// If false or null, only non-archived threads are returned.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub archived: Option<Option<bool>>,
    /// Omit to include every section, set to `null` for unsectioned threads,
    /// or provide a section ID to return only threads in that section.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub section_id: Option<Option<String>>,
    /// Omit to include every project, set to null for unassigned threads,
    /// or provide a project ID to return only threads in that project.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Option<String>>,
    /// Optional cwd filter or filters; when set, only threads whose session cwd
    /// exactly matches one of these paths are returned.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<ThreadListParamsCwd>>,
    /// If true, return from the state DB without scanning JSONL rollouts to
    /// repair thread metadata. Omitted or false preserves scan-and-repair
    /// behavior.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub use_state_db_only: Option<bool>,
    /// Optional substring filter for the extracted thread title.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub search_term: Option<Option<String>>,
    /// Optional direct parent thread filter. Mutually exclusive with `ancestorThreadId`.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<Option<String>>,
    /// Optional ancestor thread filter. Returns spawned descendants at any depth, excluding the
    /// ancestor itself. Mutually exclusive with `parentThreadId`.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub ancestor_thread_id: Option<Option<String>>,
}
