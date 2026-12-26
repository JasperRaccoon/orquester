//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookOutputEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::HookOutputEntryKind;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HookOutputEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub kind: HookOutputEntryKind,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub text: String,
}
