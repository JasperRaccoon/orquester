//! Port of apps/daemon/src/agent-host/adapters/grok/fixtures.ts
//!
//! The recorded-capture reader shared by the Grok adapter's replay tests (spec §9).
//!
//! The fixtures under `apps/daemon/test/fixtures/grok/` are real ACP traffic from `grok 1.0.34`. This module only reads them; it holds no
//! assertions, so a test can feed the same frames through the normaliser, through the peer, or through the session without duplicating the parser.
//! Test support: a missing or malformed fixture panics.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// The captures' directory.
pub static GROK_FIXTURES_DIR: LazyLock<String> = LazyLock::new(|| rt::testing::fixture_path("grok"));

rt::string_enum! {
    /// Who a [`CaptureEntry`]'s frame came from.
    pub enum CaptureDirection { Send = "send", Recv = "recv", Stderr = "stderr", Note = "note" }
}

/// One line of a capture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptureEntry {
    /// Milliseconds since the child was spawned.
    #[serde(with = "rt::serde_ext::int")]
    pub t: i64,
    pub dir: CaptureDirection,
    pub frame: Value,
}

/// Every line of the capture `file`, in order.
pub fn read_capture(file: &str) -> Vec<CaptureEntry> {
    todo!()
}

/// A JSON-RPC frame's `error`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonRpcFrameError {
    #[serde(with = "rt::serde_ext::int")]
    pub code: i64,
    pub message: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A JSON-RPC frame as captured. `id` is a number or a string.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonRpcFrame {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcFrameError>,
}

/// Every frame the AGENT sent us, in order.
pub fn agent_frames(entries: &[CaptureEntry]) -> Vec<JsonRpcFrame> {
    todo!()
}

/// The `session/prompt` results of a capture, in order.
pub fn prompt_results(entries: &[CaptureEntry]) -> Vec<Map<String, Value>> {
    todo!()
}
