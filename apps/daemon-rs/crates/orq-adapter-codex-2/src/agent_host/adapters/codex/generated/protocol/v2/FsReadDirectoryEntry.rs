//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsReadDirectoryEntry.ts
use serde::{Deserialize, Serialize};

/// A directory entry returned by `fs/readDirectory`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsReadDirectoryEntry {
    /// Direct child entry name only, not an absolute or relative path.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub file_name: String,
    /// Whether this entry resolves to a directory.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub is_directory: bool,
    /// Whether this entry resolves to a regular file.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub is_file: bool,
}
