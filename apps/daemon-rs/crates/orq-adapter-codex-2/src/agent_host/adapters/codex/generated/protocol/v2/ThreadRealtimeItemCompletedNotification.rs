//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeItemCompletedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadRealtimeItem;

/// EXPERIMENTAL - a realtime timeline item published after canonical commit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeItemCompletedNotification {
    pub thread_id: String,
    pub item: ThreadRealtimeItem,
}
