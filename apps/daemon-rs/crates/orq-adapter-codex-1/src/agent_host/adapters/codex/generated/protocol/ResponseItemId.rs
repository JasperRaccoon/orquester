//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ResponseItemId.ts

/// A Responses API item ID. New IDs require an explicit prefix; deserialization
/// remains permissive so legacy rollouts can still be read.
pub type ResponseItemId = String;
