//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecTerminateResponse.ts
use ::serde_json::Value;

/// Empty success response for `command/exec/terminate`.
pub type CommandExecTerminateResponse = ::serde_json::Map<String, Value>;
