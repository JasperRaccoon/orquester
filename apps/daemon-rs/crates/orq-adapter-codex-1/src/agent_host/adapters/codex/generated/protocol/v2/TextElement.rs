//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TextElement.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ByteRange;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextElement {
    /// Byte range in the parent `text` buffer that this element occupies.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub byte_range: ByteRange,
    /// Optional human-readable placeholder for the element, displayed in the UI.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub placeholder: Option<String>,
}
