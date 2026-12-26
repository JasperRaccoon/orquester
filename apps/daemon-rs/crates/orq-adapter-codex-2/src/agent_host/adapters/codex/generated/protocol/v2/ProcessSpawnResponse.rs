//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessSpawnResponse.ts
use ::serde_json::Value;

/// Successful response for `process/spawn`.
pub type ProcessSpawnResponse = ::serde_json::Map<String, Value>;
