//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsCreateDirectoryResponse.ts
use ::serde_json::Value;

/// Successful response for `fs/createDirectory`.
pub type FsCreateDirectoryResponse = ::serde_json::Map<String, Value>;
