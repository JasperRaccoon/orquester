//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsCopyResponse.ts
use ::serde_json::Value;

/// Successful response for `fs/copy`.
pub type FsCopyResponse = ::serde_json::Map<String, Value>;
