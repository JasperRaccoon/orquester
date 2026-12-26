//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsUnwatchResponse.ts
use ::serde_json::Value;

/// Successful response for `fs/unwatch`.
pub type FsUnwatchResponse = ::serde_json::Map<String, Value>;
