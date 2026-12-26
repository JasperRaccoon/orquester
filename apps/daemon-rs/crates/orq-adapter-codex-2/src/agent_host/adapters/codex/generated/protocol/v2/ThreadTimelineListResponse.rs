//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTimelineListResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadTimelineEntry;

/// EXPERIMENTAL - a bounded timeline page with its resolved opening voice state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTimelineListResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<ThreadTimelineEntry>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub next_cursor: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub active_realtime_session_at_page_start: Option<String>,
}
