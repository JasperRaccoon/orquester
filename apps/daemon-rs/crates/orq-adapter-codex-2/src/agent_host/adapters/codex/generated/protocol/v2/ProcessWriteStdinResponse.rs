//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessWriteStdinResponse.ts
use ::serde_json::Value;

/// Empty success response for `process/writeStdin`.
pub type ProcessWriteStdinResponse = ::serde_json::Map<String, Value>;
