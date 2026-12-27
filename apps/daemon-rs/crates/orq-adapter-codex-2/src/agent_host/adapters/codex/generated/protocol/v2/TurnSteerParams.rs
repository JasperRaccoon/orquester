//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnSteerParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{AdditionalContextEntry, UserInput};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnSteerParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub client_user_message_id: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub input: Vec<UserInput>,
    /// Optional metadata to enrich Codex's ResponsesAPI turn metadata.
    ///
    /// Entries are flattened into the JSON string sent as
    /// `client_metadata["x-codex-turn-metadata"]` on ResponsesAPI HTTP and websocket requests.
    ///
    /// They are not sent as top-level ResponsesAPI `client_metadata` keys, and reserved keys
    /// such as `session_id`, `thread_id`, `turn_id`, and `window_id` cannot be overridden.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub responsesapi_client_metadata: Option<Option<IndexMap<String, String>>>,
    /// Optional client-provided context fragments keyed by an opaque source identifier.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<Option<IndexMap<String, AdditionalContextEntry>>>,
    /// Required active turn id precondition. The request fails when it does not
    /// match the currently active turn.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub expected_turn_id: String,
}
