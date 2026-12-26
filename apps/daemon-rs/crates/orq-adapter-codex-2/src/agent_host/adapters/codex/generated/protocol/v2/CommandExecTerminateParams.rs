//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecTerminateParams.ts
use serde::{Deserialize, Serialize};

/// Terminate a running `command/exec` session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecTerminateParams {
    /// Client-supplied, connection-scoped `processId` from the original
    /// `command/exec` request.
    pub process_id: String,
}
