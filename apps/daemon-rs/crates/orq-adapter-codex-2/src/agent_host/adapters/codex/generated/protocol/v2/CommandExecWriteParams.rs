//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CommandExecWriteParams.ts
use serde::{Deserialize, Serialize};

/// Write stdin bytes to a running `command/exec` session, close stdin, or
/// both.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandExecWriteParams {
    /// Client-supplied, connection-scoped `processId` from the original
    /// `command/exec` request.
    pub process_id: String,
    /// Optional base64-encoded stdin bytes to write.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub delta_base64: Option<Option<String>>,
    /// Close stdin after writing `deltaBase64`, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_stdin: Option<bool>,
}
