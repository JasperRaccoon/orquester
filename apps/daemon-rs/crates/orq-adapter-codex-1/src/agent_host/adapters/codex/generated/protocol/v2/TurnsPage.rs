//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnsPage.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::Turn;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnsPage {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub data: Vec<Turn>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub next_cursor: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub backwards_cursor: Option<String>,
}
