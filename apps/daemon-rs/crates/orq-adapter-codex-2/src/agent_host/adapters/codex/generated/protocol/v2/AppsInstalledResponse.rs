//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsInstalledResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::InstalledApp;

/// The installed connectors in one committed runtime snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsInstalledResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub apps: Vec<InstalledApp>,
}
