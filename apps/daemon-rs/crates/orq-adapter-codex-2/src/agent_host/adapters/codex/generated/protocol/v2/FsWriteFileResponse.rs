//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsWriteFileResponse.ts
use ::serde_json::Value;

/// Successful response for `fs/writeFile`.
pub type FsWriteFileResponse = ::serde_json::Map<String, Value>;
