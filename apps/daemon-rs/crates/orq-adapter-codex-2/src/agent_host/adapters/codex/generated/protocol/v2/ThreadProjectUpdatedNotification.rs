//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadProjectUpdatedNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadProjectUpdatedNotification {
    pub thread_id: String,
    pub project_id: Option<String>,
}
