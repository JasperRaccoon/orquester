//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MisalignmentSteer.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MisalignmentSteer {
    pub message: String,
}
