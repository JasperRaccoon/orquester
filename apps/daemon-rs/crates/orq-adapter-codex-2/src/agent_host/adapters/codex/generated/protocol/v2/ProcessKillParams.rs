//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessKillParams.ts
use serde::{Deserialize, Serialize};

/// Terminate a running `process/spawn` session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessKillParams {
    /// Client-supplied, connection-scoped `processHandle` from `process/spawn`.
    pub process_handle: String,
}
