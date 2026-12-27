//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadDecrementElicitationResponse.ts
use serde::{Deserialize, Serialize};

/// Response for `thread/decrement_elicitation`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadDecrementElicitationResponse {
    /// Current out-of-band elicitation count after the decrement.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub count: i64,
    /// Whether timeout accounting remains paused after applying the decrement.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub paused: bool,
}
