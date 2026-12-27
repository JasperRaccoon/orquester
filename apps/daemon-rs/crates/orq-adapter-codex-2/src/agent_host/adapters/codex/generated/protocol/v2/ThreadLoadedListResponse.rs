//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadLoadedListResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadLoadedListResponse {
    /// Thread ids for sessions currently loaded in memory.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<String>,
    /// Opaque cursor to pass to the next call to continue after the last item.
    /// if None, there are no more items to return.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub next_cursor: Option<String>,
}
