//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsRemoveResponse.ts
use ::serde_json::Value;

/// Successful response for `fs/remove`.
pub type FsRemoveResponse = ::serde_json::Map<String, Value>;
