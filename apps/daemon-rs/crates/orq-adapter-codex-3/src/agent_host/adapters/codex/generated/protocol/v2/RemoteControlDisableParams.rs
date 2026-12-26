//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlDisableParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteControlDisableParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
}
