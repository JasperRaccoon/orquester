//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollaborationModeMask.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{ModeKind, ReasoningEffort};

/// EXPERIMENTAL - collaboration mode preset metadata for clients.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollaborationModeMask {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub mode: Option<ModeKind>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub model: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub reasoning_effort: Option<ReasoningEffort>,
}
