//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSearchParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{SortDirection, ThreadSearchSortKey, ThreadSourceKind};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSearchParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional page size; defaults to a reasonable server-side value.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Optional sort key; defaults to created_at.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sort_key: Option<Option<ThreadSearchSortKey>>,
    /// Optional sort direction; defaults to descending (newest first).
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<Option<SortDirection>>,
    /// Optional source filter; when set, only sessions from these source kinds
    /// are returned. When omitted or empty, defaults to interactive sources.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub source_kinds: Option<Option<Vec<ThreadSourceKind>>>,
    /// Optional archived filter; when set to true, only archived threads are returned.
    /// If false or null, only non-archived threads are returned.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub archived: Option<Option<bool>>,
    /// Required substring/full-text query for thread search.
    pub search_term: String,
}
