//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelsRequirements.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::NewThreadModelDefaults;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelsRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub new_thread: Option<NewThreadModelDefaults>,
}
