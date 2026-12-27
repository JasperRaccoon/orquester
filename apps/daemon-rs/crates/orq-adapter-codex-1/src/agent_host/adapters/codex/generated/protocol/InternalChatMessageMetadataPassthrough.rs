//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/InternalChatMessageMetadataPassthrough.ts
use serde::{Deserialize, Serialize};

/// Internal Responses API passthrough metadata copied into underlying chat messages.
///
/// Responses API strongly types this payload. Do not modify it without first getting API
/// approval and making the corresponding Responses API change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InternalChatMessageMetadataPassthrough {
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
