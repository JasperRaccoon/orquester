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
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, AttachmentEncoding, StoreAttachment, StoreAttachmentInput};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ChatImageMimeType, ImageToolReference, MAX_TURN_IMAGE_BYTES, RuntimeEventBody, RuntimeItemStatus, read_image_tool_reference,
    sniff_chat_image,
};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Error, Result, base64, fs, json, path, promise, str16};
use serde_json::{Value, json};
use std::rc::Rc;

/// The `imageGeneration` arm of a `CodexThreadItem`, as the frame carried it.
pub type CodexImageGenerationItem = Value;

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

/// The detail of a failed image item, from the provider's failure (`ImageGenerationFailure`, or `null`, or none).
pub fn image_generation_failure_detail(failure: Option<&Value>) -> String {
    let field = |key: &str| failure.and_then(|failure| failure.get(key));
    if field("type").and_then(Value::as_str) != Some("usageLimitExceeded") {
        return "Codex image generation failed".to_owned();
    }
    let resets = reset_time(field("resetsAt")).map(|resets| format!("; it resets at {resets}")).unwrap_or_default();
    format!("Codex image generation failed: usage limit reached{resets}")
}

/// `resetsAt` as ISO-8601; the protocol's stamps are Unix seconds (milliseconds tolerated).
fn reset_time(value: Option<&Value>) -> Option<String> {
    let value = value.and_then(json::num).filter(|value| value.is_finite() && *value > 0.0)?;
    Date::new(if value < 1e12 { value * 1000.0 } else { value }).to_iso_string().ok()
}

/// The item's `result`, when it is a string with something in it.
fn result_of(item: &CodexImageGenerationItem) -> Option<&str> {
    item.get("result").and_then(Value::as_str).filter(|result| !result.is_empty())
}

fn saved_path_of(item: &CodexImageGenerationItem) -> Option<&str> {
    item.get("savedPath").and_then(Value::as_str)
}

/// Whether a completed item has an image to store (it may still fail to read).
pub fn has_image_source(item: &CodexImageGenerationItem) -> bool {
    item.get("failure").is_some_and(Value::is_null) && (result_of(item).is_some() || saved_path_of(item).is_some())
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
    let not_saved = || CodexImageOutcome::Failure(IMAGE_NOT_SAVED.to_owned());
    let Some(store) = input.context.store_attachment.clone() else { return not_saved() };
    let (logger, thread_id, item_id) = (input.context.logger.clone(), input.thread_id.clone(), input.item.get("id").cloned());
    let options = DeadlineOptions::new("codex image store", IMAGE_STORE_TIMEOUT_MS).signal(input.signal.clone());
    match with_deadline(store_image(input, store), options).await {
        Ok(outcome) => outcome.unwrap_or_else(not_saved),
        Err(error) => {
            let detail = json!({ "threadId": thread_id, "itemId": item_id, "error": error.message() });
            logger.warn("codex: a generated image could not be stored", Some(detail.into()));
            not_saved()
        }
    }
}

/// `None`: the picture was not saved.
async fn store_image(input: StoreCodexImageInput, store: StoreAttachment) -> Result<Option<CodexImageOutcome>> {
    let failure = |detail: &str| Ok(Some(CodexImageOutcome::Failure(detail.to_owned())));
    let Some(bytes) = image_bytes(&input).await? else { return failure(NO_IMAGE) };
    let Some(sniffed) = sniff_chat_image(&bytes) else {
        return failure("Codex image generation returned something that is not an image");
    };
    if input.signal.aborted() {
        return Ok(None);
    }
    let attachment = StoreAttachmentInput {
        name: format!("codex-image.{}", mime_extension(sniffed.mime_type)),
        mime_type: sniffed.mime_type.to_string(),
        bytes: base64::encode(bytes),
        encoding: Some(AttachmentEncoding::Base64),
    };
    let attachment_id = store(&input.thread_id, attachment).await?;
    let revised_prompt = input.item.get("revisedPrompt").filter(|prompt| !prompt.is_null());
    // An absent member and a `null` one read the same.
    let image_ref = read_image_tool_reference(&json!({
        "images": [{
            "attachmentId": attachment_id,
            "mimeType": sniffed.mime_type,
            "width": sniffed.width,
            "height": sniffed.height,
            "caption": revised_prompt,
        }],
        "revisedPrompt": revised_prompt,
    }));
    Ok(image_ref.map(CodexImageOutcome::ImageRef))
}

/// The image's bytes: `result` decoded, else the `savedPath` file; `None` when neither holds any.
async fn image_bytes(input: &StoreCodexImageInput) -> Result<Option<Vec<u8>>> {
    if let Some(result) = result_of(&input.item) {
        // Base64 is 4 characters per 3 bytes: refuse before decoding what the store would refuse anyway.
        if str16::len(result) as i64 > (MAX_TURN_IMAGE_BYTES + 2) / 3 * 4 + 4 {
            return Err(Error::new("the generated image is over the image size limit"));
        }
        let bytes = base64::decode(result);
        if !bytes.is_empty() {
            return Ok(Some(bytes));
        }
    }
    match (saved_path_of(&input.item), &input.codex_home) {
        (Some(saved_path), Some(codex_home)) => read_saved_image(saved_path, codex_home).await,
        _ => Ok(None),
    }
}

/// The file Codex saved, read only when it is a regular file (never a symlink) inside the session's CODEX_HOME after realpath resolution, and
/// within the image size limit.
async fn read_saved_image(saved_path: &str, codex_home: &str) -> Result<Option<Vec<u8>>> {
    if !path::is_absolute(saved_path) {
        return Ok(None);
    }
    let real_paths = [codex_home, saved_path].map(|path| {
        let path = path.to_owned();
        async move { fs::realpath(&path).await }
    });
    let real_paths = promise::all(real_paths).await?;
    let [home, real] = real_paths.as_slice() else { return Ok(None) };
    if !real.strip_prefix(home.as_str()).is_some_and(|rest| rest.starts_with(path::SEP)) {
        return Ok(None);
    }
    let stat = fs::lstat(real).await?;
    if !stat.is_file() || stat.size == 0 || stat.size > MAX_TURN_IMAGE_BYTES {
        return Ok(None);
    }
    let handle = fs::open(real, "r").await?;
    let bytes = handle.read_up_to(stat.size as usize, Some(0)).await;
    handle.close().await?;
    bytes.map(Some)
}

/// The completed row of `item_ids` (the item's own id, and a collab child's namespaced one) with the outcome on it: the reference on
/// `data.imageRef` and `completed`, or `failed` with the reason as its `detail`. Any other draft comes back as it was.
pub fn with_image_outcome(item_ids: IndexSet<String>, outcome: CodexImageOutcome) -> Rc<dyn Fn(RuntimeEventDraft) -> RuntimeEventDraft> {
    Rc::new(move |mut draft| {
        let ours = draft.item_id.as_ref().is_some_and(|item_id| item_ids.contains(item_id));
        if let RuntimeEventBody::ItemCompleted(payload) = &mut draft.body
            && ours
            && payload.item_type == CanonicalItemType::ImageGeneration
        {
            // The classified row (`items.rs`) carries no `data`, and a `detail` only when failed.
            match &outcome {
                CodexImageOutcome::ImageRef(image_ref) => {
                    payload.status = Some(RuntimeItemStatus::Completed);
                    payload.data = Some(json!({ "imageRef": image_ref }));
                }
                CodexImageOutcome::Failure(failure) => {
                    payload.status = Some(RuntimeItemStatus::Failed);
                    payload.detail = Some(failure.clone());
                }
            }
        }
        draft
    })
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
