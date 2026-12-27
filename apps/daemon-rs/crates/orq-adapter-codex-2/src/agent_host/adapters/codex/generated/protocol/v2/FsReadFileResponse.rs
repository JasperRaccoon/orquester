//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FsReadFileResponse.ts
use serde::{Deserialize, Serialize};

/// Base64-encoded file contents returned by `fs/readFile`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FsReadFileResponse {
    /// File contents encoded as base64.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data_base64: String,
}
