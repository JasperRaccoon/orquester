//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecWriteResponse.ts
use ::serde_json::Value;

/// Empty success response for `command/exec/write`.
pub type CommandExecWriteResponse = ::serde_json::Map<String, Value>;
