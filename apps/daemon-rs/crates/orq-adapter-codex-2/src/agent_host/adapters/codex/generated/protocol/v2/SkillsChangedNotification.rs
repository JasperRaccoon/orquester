//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsChangedNotification.ts
use ::serde_json::Value;

/// Notification emitted when watched local skill files change.
///
/// Treat this as an invalidation signal and re-run `skills/list` with the
/// client's current parameters when refreshed skill metadata is needed.
pub type SkillsChangedNotification = ::serde_json::Map<String, Value>;
