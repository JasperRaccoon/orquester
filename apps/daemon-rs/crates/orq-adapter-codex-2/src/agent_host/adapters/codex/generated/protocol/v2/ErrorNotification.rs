//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ErrorNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::TurnError;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ErrorNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub error: TurnError,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub will_retry: bool,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
}
