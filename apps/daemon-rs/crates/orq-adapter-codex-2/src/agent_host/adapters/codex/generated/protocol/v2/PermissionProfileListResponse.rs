//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PermissionProfileListResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::PermissionProfileSummary;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionProfileListResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<PermissionProfileSummary>,
    /// Opaque cursor to pass to the next call to continue after the last item.
    /// If None, there are no more items to return.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub next_cursor: Option<String>,
}
