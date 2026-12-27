//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadBackgroundTerminalsListResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadBackgroundTerminal;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadBackgroundTerminalsListResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<ThreadBackgroundTerminal>,
    /// Opaque cursor to pass to the next call to continue after the last item.
    /// If None, there are no more items to return.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub next_cursor: Option<String>,
}
