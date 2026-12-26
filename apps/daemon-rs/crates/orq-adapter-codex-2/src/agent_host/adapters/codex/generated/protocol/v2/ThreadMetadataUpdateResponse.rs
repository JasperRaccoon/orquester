//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadMetadataUpdateResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::Thread;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadMetadataUpdateResponse {
    pub thread: Thread,
}
