//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRealtimeStartParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{CodexResponseHandoffMode, RealtimeConversationVersion, RealtimeOutputModality, RealtimeVoice};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ThreadRealtimeInitialItem, ThreadRealtimeStartTransport};

/// EXPERIMENTAL - start a thread-scoped realtime session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRealtimeStartParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    /// Leaves Codex response handoffs to the client's explicit append calls instead of forwarding
    /// them automatically. Defaults to false.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub client_managed_handoffs: Option<Option<bool>>,
    /// Controls whether a realtime V3 delegation produces an acknowledgement filler.
    /// Omitted values preserve the Realtime API's default behavior.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub delegation_ack_filler: Option<Option<bool>>,
    /// Routes any transcript tail remaining at session end through Codex. Defaults to false.
    /// TODO: Remove this rollout knob once transcript-tail flushing is always enabled.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub flush_transcript_tail_on_session_end: Option<Option<bool>>,
    /// Sends automatic Codex responses as realtime conversation items instead of handoff appends.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub codex_responses_as_items: Option<Option<bool>>,
    /// Optional prefix added to automatic Codex response items when `codexResponsesAsItems` is true.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub codex_response_item_prefix: Option<Option<String>>,
    /// Selects how automatic Codex responses are routed in Frameless Bidi sessions. Omitted values
    /// default to `thinking`. Realtime V1 and V2 ignore this setting.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub codex_response_handoff_mode: Option<Option<CodexResponseHandoffMode>>,
    /// Overrides BEM channel prefixes by `analysis`, `commentary`, or `final`.
    /// Omitted channels retain their default uppercase bracketed prefixes.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub codex_response_handoff_channel_prefixes: Option<Option<IndexMap<String, Vec<String>>>>,
    /// Overrides the configured realtime model for this session only.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    /// Selects text or audio output for the realtime session. Transport and voice stay
    /// independent so clients can choose how they connect separately from what the model emits.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub output_modality: RealtimeOutputModality,
    /// Set to false to start without Codex's startup context. Omitted or null includes it.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub include_startup_context: Option<Option<bool>>,
    /// Adds complete role-bearing text items to the initial Frameless Bidi session history.
    /// This is only supported by realtime V3 and is sent during session startup. Requests are
    /// limited to 128 items and 8,192 estimated text tokens in total.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub initial_items: Option<Option<Vec<ThreadRealtimeInitialItem>>>,
    /// Developer instructions given to the backing Codex model when this realtime session starts.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub realtime_start_instructions: Option<Option<String>>,
    /// Developer instructions given to the backing Codex model when this realtime session ends.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub realtime_end_instructions: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub realtime_session_id: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub transport: Option<Option<ThreadRealtimeStartTransport>>,
    /// Overrides the configured realtime protocol version for this session only.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub version: Option<Option<RealtimeConversationVersion>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub voice: Option<Option<RealtimeVoice>>,
}
