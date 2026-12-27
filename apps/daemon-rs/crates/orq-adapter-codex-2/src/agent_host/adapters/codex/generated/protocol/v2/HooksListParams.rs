//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HooksListParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksListParams {
    /// When empty, defaults to the current session working directory.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
}
