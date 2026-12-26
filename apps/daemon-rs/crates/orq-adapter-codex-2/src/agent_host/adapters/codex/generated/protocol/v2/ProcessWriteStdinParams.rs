//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProcessWriteStdinParams.ts
use serde::{Deserialize, Serialize};

/// Write stdin bytes to a running `process/spawn` session, close stdin, or
/// both.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessWriteStdinParams {
    /// Client-supplied, connection-scoped `processHandle` from `process/spawn`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub process_handle: String,
    /// Optional base64-encoded stdin bytes to write.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub delta_base64: Option<Option<String>>,
    /// Close stdin after writing `deltaBase64`, if present.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub close_stdin: Option<bool>,
}
