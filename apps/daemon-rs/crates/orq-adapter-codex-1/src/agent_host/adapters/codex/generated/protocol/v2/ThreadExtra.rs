//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadExtra.ts
use ::serde_json::Value;

/// Extra app-server data for a thread.
pub type ThreadExtra = ::serde_json::Map<String, Value>;
