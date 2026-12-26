//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollaborationModeMask.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{ModeKind, ReasoningEffort};

/// EXPERIMENTAL - collaboration mode preset metadata for clients.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollaborationModeMask {
    pub name: String,
    pub mode: Option<ModeKind>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
}
