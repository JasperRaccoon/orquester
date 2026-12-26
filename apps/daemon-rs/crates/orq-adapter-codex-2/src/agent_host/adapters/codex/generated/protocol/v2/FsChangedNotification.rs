//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsChangedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Filesystem watch notification emitted for `fs/watch` subscribers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsChangedNotification {
    /// Watch identifier previously provided to `fs/watch`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub watch_id: String,
    /// File or directory paths associated with this event.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub changed_paths: Vec<AbsolutePathBuf>,
}
