//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeItem.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::{ThreadRealtimeBemItemPresentation, ThreadRealtimeSessionOutcome, ThreadRealtimeTranscriptRole};

/// The members of `ThreadRealtimeItem` that go with its `type`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ThreadRealtimeItemType {
    #[serde(rename = "realtimeSessionStarted")]
    RealtimeSessionStarted,
    #[serde(rename = "transcriptSegment")]
    TranscriptSegment {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        role: ThreadRealtimeTranscriptRole,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        text: String,
    },
    #[serde(rename = "bemItemPromoted")]
    BemItemPromoted {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        turn_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        item_id: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        presentation: ThreadRealtimeBemItemPresentation,
    },
    #[serde(rename = "realtimeSessionClosed")]
    RealtimeSessionClosed {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        outcome: ThreadRealtimeSessionOutcome,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ThreadRealtimeItemType {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}

/// EXPERIMENTAL - a thread-scoped realtime item in the canonical timeline.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeItem {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub realtime_session_id: String,
    #[serde(flatten)]
    pub r#type: ThreadRealtimeItemType,
}
