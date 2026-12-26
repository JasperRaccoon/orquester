//! Port of apps/daemon/src/agent-host/adapters/codex/image-generation.ts
//!
//! Codex adapter: Codex's own built-in image tool (design `2026-11-10-gpt-image-plugin-design.md` §9.4).
//!
//! The app-server reports a generated image as an `imageGeneration` item whose completion carries the picture whole: `result` (base64), and
//! on newer CLIs `savedPath` (the copy Codex wrote under `$CODEX_HOME/generated_images/`). The bytes never go into the event log: the session
//! stores them as one of the thread's attachments, behind the frame hold (`McpAppFrameHold`, so the row keeps its place ahead of the reply),
//! and writes only the reference (`data.imageRef`, an [`ImageToolReference`]) on the completed row.
//!
//! Replay never stores: the log holds the reference, and a resumed thread's history import (`history.rs`) projects the item without one.
use super::normalise::RuntimeEventDraft;
use indexmap::IndexSet;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::{ImageGenerationFailure, ImageGenerationItem};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, StoreAttachment};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ChatImageMimeType, ImageToolReference};
use rt::abort::AbortSignal;
use std::rc::Rc;

/// The `imageGeneration` arm of a `CodexThreadItem`.
pub type CodexImageGenerationItem = ImageGenerationItem;

/// How long storing one image may hold the session's frames.
const IMAGE_STORE_TIMEOUT_MS: i64 = 30_000;

/// A completed image item's failure detail when it holds no picture.
pub const NO_IMAGE: &str = "Codex image generation returned no image";
/// A completed image item's failure detail when its picture was not stored.
pub const IMAGE_NOT_SAVED: &str = "Codex generated an image, but it could not be saved";

/// What a completed image item comes to: the stored image's reference, or why there is none.
#[derive(Clone, Debug, PartialEq)]
pub enum CodexImageOutcome {
    ImageRef(ImageToolReference),
    Failure(String),
}

/// The detail of a failed image item, from the provider's failure (or none).
pub fn image_generation_failure_detail(failure: Option<&ImageGenerationFailure>) -> String {
    todo!()
}

/// Whether a completed item has an image to store (it may still fail to read).
pub fn has_image_source(item: &CodexImageGenerationItem) -> bool {
    item.failure.is_none() && (!item.result.is_empty() || item.saved_path.is_some())
}

/// What [`store_codex_image`] uses of an [`AdapterContext`].
#[derive(Clone)]
pub struct CodexImageContext {
    pub logger: Rc<dyn AdapterLogger>,
    /// `None`: no image can be stored.
    pub store_attachment: Option<StoreAttachment>,
}

impl From<&AdapterContext> for CodexImageContext {
    fn from(context: &AdapterContext) -> Self {
        Self { logger: context.logger.clone(), store_attachment: context.store_attachment.clone() }
    }
}

/// [`store_codex_image`]'s input.
#[derive(Clone)]
pub struct StoreCodexImageInput {
    pub context: CodexImageContext,
    pub thread_id: String,
    pub item: CodexImageGenerationItem,
    /// The host CODEX_HOME the session runs with; `savedPath` is read only from inside it. `None` (unknown, or a box's path): `savedPath` is
    /// never read.
    pub codex_home: Option<String>,
    pub signal: AbortSignal,
}

/// Store a completed item's image as a thread attachment and answer its reference, or why it could not be. Never fails.
pub async fn store_codex_image(input: StoreCodexImageInput) -> CodexImageOutcome {
    todo!()
}

/// The completed row of `item_ids` (the item's own id, and a collab child's namespaced one) with the outcome on it: the reference on
/// `data.imageRef` and `completed`, or `failed` with the reason as its `detail`. Any other draft comes back as it was.
pub fn with_image_outcome(item_ids: IndexSet<String>, outcome: CodexImageOutcome) -> Rc<dyn Fn(RuntimeEventDraft) -> RuntimeEventDraft> {
    todo!()
}

/// The stored attachment's file extension.
const fn mime_extension(mime_type: ChatImageMimeType) -> &'static str {
    match mime_type {
        ChatImageMimeType::Png => "png",
        ChatImageMimeType::Jpeg => "jpg",
        ChatImageMimeType::Webp => "webp",
        ChatImageMimeType::Gif => "gif",
    }
}
