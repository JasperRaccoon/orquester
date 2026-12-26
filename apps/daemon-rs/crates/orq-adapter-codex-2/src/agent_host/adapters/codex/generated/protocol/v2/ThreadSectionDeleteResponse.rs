//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionDeleteResponse.ts
use ::serde_json::Value;

/// Successful deletion does not return additional section data.
pub type ThreadSectionDeleteResponse = ::serde_json::Map<String, Value>;
