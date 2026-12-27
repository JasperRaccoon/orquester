//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentStatusParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for reading the current status of one configured environment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentStatusParams {
    /// Environment id to inspect.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub environment_id: String,
}
