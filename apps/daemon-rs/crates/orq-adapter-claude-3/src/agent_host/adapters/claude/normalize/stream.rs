//! `normalize.ts` 1545–1976 and 4833–4836: the parent's `stream_event` frames and the assistant text blocks.
use super::ClaudeNormalizer;
use super::state::SharedTextBlock;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::json::Value;

/// `assistant_text_blocks` key: the owning API message, then the content index.
pub(super) fn text_block_key(message_id: Option<&str>, index: i64) -> String {
    format!("{}:{index}", message_id.unwrap_or("?"))
}

/// What `ensure_assistant_text_block` found or made, and the events that announce a new one.
pub(super) struct EnsuredTextBlock {
    pub state: SharedTextBlock,
    pub events: Vec<RuntimeEvent>,
}

impl ClaudeNormalizer {
    /// One `stream_event` of the parent. A NESTED stream frame is dropped whole: every piece of state this keeps belongs to the PARENT's
    /// message, and a subagent's indexes restart at 0 just like the parent's. Nothing is lost: the CLI forwards a subagent's narration as
    /// COMPLETE `assistant`/`user` messages carrying `parent_tool_use_id`.
    pub(super) fn handle_stream_event(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `content_block_delta`: text, thinking, or a call's input as it grows.
    fn handle_content_block_delta(&self, message: &SDKMessage, event: &Value) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `content_block_start`: a text block, or a call. Only the parent's own stream reaches here.
    fn handle_content_block_start(&self, message: &SDKMessage, event: &Value) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The turn's text block at this message and index, opened when it is new. `None` with no turn. An empty `fallback_text` changes nothing.
    pub(super) fn ensure_assistant_text_block(
        &self,
        message_id: Option<&str>,
        index: i64,
        fallback_text: Option<&str>,
    ) -> Option<EnsuredTextBlock> {
        todo!()
    }

    /// Complete a text block once: when its stream closed, or at once with `force`. A block whose text never streamed still carries its text,
    /// or the timeline shows an empty bubble.
    pub(super) fn complete_assistant_text_block(&self, state: &SharedTextBlock, force: bool, method: &str, payload: &Value) -> Vec<RuntimeEvent> {
        todo!()
    }
}
