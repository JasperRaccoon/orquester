//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionUpdateResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadSection;

/// The independently persisted section after its name is updated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSectionUpdateResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub section: ThreadSection,
}
