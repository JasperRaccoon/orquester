//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelServiceTier.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelServiceTier {
    pub id: String,
    pub name: String,
    pub description: String,
}
