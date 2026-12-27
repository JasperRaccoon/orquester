//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AdditionalFileSystemPermissions.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;
use crate::agent_host::adapters::codex::generated::protocol::v2::FileSystemSandboxEntry;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AdditionalFileSystemPermissions {
    /// This will be removed in favor of `entries`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub read: Option<Vec<LegacyAppPathString>>,
    /// This will be removed in favor of `entries`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub write: Option<Vec<LegacyAppPathString>>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub glob_scan_max_depth: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<FileSystemSandboxEntry>>,
}
