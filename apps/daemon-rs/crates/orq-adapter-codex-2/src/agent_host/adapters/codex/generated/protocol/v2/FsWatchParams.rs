//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsWatchParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

/// Start filesystem watch notifications for an absolute path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsWatchParams {
    /// Connection-scoped watch identifier used for `fs/unwatch` and `fs/changed`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub watch_id: String,
    /// Absolute file or directory path to watch.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: AbsolutePathBuf,
}
