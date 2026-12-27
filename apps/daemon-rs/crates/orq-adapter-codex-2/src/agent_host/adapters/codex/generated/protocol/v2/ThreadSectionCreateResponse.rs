//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionCreateResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ThreadSection;

/// The independently persisted section created by the server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSectionCreateResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub section: ThreadSection,
}
