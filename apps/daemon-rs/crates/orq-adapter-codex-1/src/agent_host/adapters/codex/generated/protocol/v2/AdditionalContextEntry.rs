//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AdditionalContextEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AdditionalContextKind;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdditionalContextEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub value: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub kind: AdditionalContextKind,
}
