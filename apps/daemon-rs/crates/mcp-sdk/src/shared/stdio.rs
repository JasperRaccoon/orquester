//! Port of `@modelcontextprotocol/sdk/shared/stdio.js`: messages as lines of JSON.
use crate::types::{JSONRPCMessage, JSONRPCMessageSchema};
use rt::Result;
use rt::json;
use std::cell::RefCell;

/// Bytes as they come in, and the messages in them.
#[derive(Default)]
pub struct ReadBuffer(RefCell<Vec<u8>>);
impl ReadBuffer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn append(&self, chunk: impl AsRef<[u8]>) {
        self.0.borrow_mut().extend_from_slice(chunk.as_ref());
    }
    /// The next whole line as a message, `None` until there is one. A line that is no message is gone once it has failed.
    pub fn read_message(&self) -> Result<Option<JSONRPCMessage>> {
        let line = {
            let mut buffer = self.0.borrow_mut();
            let Some(end) = buffer.iter().position(|b| *b == b'\n') else { return Ok(None) };
            let mut line: Vec<u8> = buffer.drain(..=end).collect();
            line.pop();
            line
        };
        let text = String::from_utf8_lossy(&line);
        deserialize_message(text.strip_suffix('\r').unwrap_or(&text)).map(Some)
    }
    /// Forgets what is there.
    pub fn clear(&self) {
        self.0.take();
    }
}
/// A line as a message; `SyntaxError` when it is no JSON, a `ZodError` when it is no message.
pub fn deserialize_message(line: &str) -> Result<JSONRPCMessage> {
    JSONRPCMessageSchema.parse(&json::parse(line)?)
}
/// The message as a line, its end included.
pub fn serialize_message(message: &JSONRPCMessage) -> String {
    json::stringify(message) + "\n"
}
