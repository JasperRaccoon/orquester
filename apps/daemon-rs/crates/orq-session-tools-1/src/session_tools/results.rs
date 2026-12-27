//! Port of apps/daemon/src/session-tools/results.ts
//!
//! Result helpers. A handler returns one of these; nothing else builds a `CallToolResult` by hand.
//!
//! The JSON form is the external `/mcp` server's ([`ok`]): the object as text AND as `structured_content`, capped at 60 000 bytes.
//! The text copy matters: Claude's `tool_result` and OpenCode's output keep only the text, and the timeline reads a tool's
//! reference fields back out of it (`api_pkg/agent_chat/session_tools.rs`).
use super::contract::SessionToolResult;
use mcp_sdk::types::ContentBlock;
use orq_api_agent_chat_13::api_pkg::agent_chat::ChatImageMimeType;
use orq_mcp_1::mcp::result::{ok, to_safe_tool_error};
use serde_json::{Map, Value};

pub use orq_mcp_1::mcp::errors::ToolError;

/// A JSON result: `value` as text and as `structured_content` (60 000-byte cap, [`ok`]).
pub fn json_result(value: Map<String, Value>) -> SessionToolResult {
    ok(value)
}

/// One image, inline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionToolImage {
    /// Base64, no `data:` prefix.
    pub data: String,
    pub mime_type: ChatImageMimeType,
}

/// An image result (MCP image content), optionally followed by a JSON object as text and `structured_content`, e.g. a screenshot
/// with its measurements. The image comes first, as providers render content in order.
pub fn image_result(image: SessionToolImage, value: Option<Map<String, Value>>) -> SessionToolResult {
    let mut content = vec![ContentBlock::image(image.data, image.mime_type.as_str())];
    let mut structured_content = None;
    if let Some(value) = value {
        let json = ok(value);
        content.extend(json.content);
        structured_content = json.structured_content;
    }
    SessionToolResult { content, structured_content, ..SessionToolResult::default() }
}

/// An `is_error` result with a code, as [`ToolError`] would produce.
pub fn error_result(code: &str, message: &str) -> SessionToolResult {
    to_safe_tool_error(&ToolError::new(code, message).into()).into()
}

/// The text a call answers with while the daemon cannot be reached (§1.1): an error result the agent can act on, never a crash or
/// a hang.
pub const DAEMON_UNAVAILABLE_MESSAGE: &str = "Orquester is restarting; retry in a few seconds.";

/// The result a call answers with while the daemon cannot be reached.
pub fn daemon_unavailable_result() -> SessionToolResult {
    SessionToolResult::error(DAEMON_UNAVAILABLE_MESSAGE)
}

/// What a call answers once it was cancelled (the provider stopped waiting for it).
pub fn cancelled_result() -> SessionToolResult {
    error_result("CANCELLED", "The call was cancelled.")
}

#[cfg(test)]
#[path = "results_test.rs"]
mod results_test;
