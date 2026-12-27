//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTimelineEntry.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{ThreadItem, ThreadRealtimeItem, TurnError, TurnStatus};

/// EXPERIMENTAL - one item or turn boundary in canonical rollout order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ThreadTimelineEntry {
    #[serde(rename = "item")]
    Item {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        position: i64,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        turn_id: String,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        item: ThreadItem,
    },
    #[serde(rename = "realtime")]
    Realtime {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        position: i64,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        item: ThreadRealtimeItem,
    },
    #[serde(rename = "turnStarted")]
    TurnStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        position: i64,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        turn_id: String,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        started_at: Option<i64>,
    },
    #[serde(rename = "turnCompleted")]
    TurnCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        position: i64,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        turn_id: String,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        status: TurnStatus,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        error: Option<TurnError>,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        started_at: Option<i64>,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        completed_at: Option<i64>,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        duration_ms: Option<i64>,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ThreadTimelineEntry {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
