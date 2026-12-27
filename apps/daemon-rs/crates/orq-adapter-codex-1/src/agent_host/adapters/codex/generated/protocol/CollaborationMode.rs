//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/CollaborationMode.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{ModeKind, Settings};

/// Collaboration mode for a Codex session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollaborationMode {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub mode: ModeKind,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub settings: Settings,
}
