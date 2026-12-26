//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsUnwatchParams.ts
use serde::{Deserialize, Serialize};

/// Stop filesystem watch notifications for a prior `fs/watch`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsUnwatchParams {
    /// Watch identifier previously provided to `fs/watch`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub watch_id: String,
}
