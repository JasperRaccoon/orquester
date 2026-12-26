//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTimelineListResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadTimelineEntry;

/// EXPERIMENTAL - a bounded timeline page with its resolved opening voice state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTimelineListResponse {
    pub data: Vec<ThreadTimelineEntry>,
    pub next_cursor: Option<String>,
    pub active_realtime_session_at_page_start: Option<String>,
}
