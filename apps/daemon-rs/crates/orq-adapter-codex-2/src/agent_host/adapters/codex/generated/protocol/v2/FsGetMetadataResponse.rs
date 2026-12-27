//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsGetMetadataResponse.ts
use serde::{Deserialize, Serialize};

/// Metadata returned by `fs/getMetadata`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsGetMetadataResponse {
    /// Whether the path resolves to a directory.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub is_directory: bool,
    /// Whether the path resolves to a regular file.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub is_file: bool,
    /// Whether the path itself is a symbolic link.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub is_symlink: bool,
    /// File creation time in Unix milliseconds when available, otherwise `0`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub created_at_ms: i64,
    /// File modification time in Unix milliseconds when available, otherwise `0`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub modified_at_ms: i64,
}
