//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessResizePtyResponse.ts
use ::serde_json::Value;

/// Empty success response for `process/resizePty`.
pub type ProcessResizePtyResponse = ::serde_json::Map<String, Value>;
