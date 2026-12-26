//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SessionMigration.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMigration {
    pub path: String,
    pub cwd: String,
    pub title: Option<String>,
}
