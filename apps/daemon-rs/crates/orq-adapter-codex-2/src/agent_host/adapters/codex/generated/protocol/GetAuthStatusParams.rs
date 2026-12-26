//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/GetAuthStatusParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GetAuthStatusParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub include_token: Option<bool>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub refresh_token: Option<bool>,
}
