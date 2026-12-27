//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelSafetyBufferingUpdatedNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelSafetyBufferingUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turn_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub use_cases: Vec<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub reasons: Vec<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub show_buffering_ui: bool,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub faster_model: Option<String>,
}
