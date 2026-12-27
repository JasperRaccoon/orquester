//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessKillResponse.ts
use ::serde_json::Value;

/// Empty success response for `process/kill`.
pub type ProcessKillResponse = ::serde_json::Map<String, Value>;
