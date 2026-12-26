//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectChangedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ProjectChangeType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectChangedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub project_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub change_type: ProjectChangeType,
}
