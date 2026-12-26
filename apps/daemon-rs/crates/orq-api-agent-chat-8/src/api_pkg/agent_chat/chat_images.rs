//! Port of packages/api/src/agent-chat/chat-images.ts
//!
//! Images shown inline in a chat (spec 2026-11-10 §9). Three producers put an image in front of the user as an inline
//! image row:
//! - the session tool `show_image` (any image file the agent points at, §9.3);
//! - the session tool `generate_image` (GPT Image, §6);
//! - Codex's own built-in image tool, an `image_generation` item (§9.4).
//!
//! Each image is a stored attachment of the thread; the row reads it back through the attachment read-back route. The
//! reference travels as the session-tool reference key `imageRef` (kept by the slimming, `session_tools`), or, for a
//! Codex item, as `data.imageRef` on the `image_generation` item.
//!
//! Where TS takes an `unknown`, `undefined` is `Value::Null` here: the same answer.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The session tool that shows image files the agent points at (§9.3).
pub const SHOW_IMAGE_TOOL_NAME: &str = "show_image";
/// The session tool that generates or edits an image with GPT Image (§6).
pub const GENERATE_IMAGE_TOOL_NAME: &str = "generate_image";
/// The session tools whose result carries an [`ImageToolReference`].
pub const IMAGE_TOOL_NAMES: &[&str] = &[SHOW_IMAGE_TOOL_NAME, GENERATE_IMAGE_TOOL_NAME];

/// The result field (and slim-kept session-tool reference key) the reference travels in.
pub const IMAGE_TOOL_REFERENCE_KEY: &str = "imageRef";

/// At most this many images in one reference (one `show_image` call).
pub const IMAGE_TOOL_MAX_IMAGES: usize = 6;
/// Caption bound, in UTF-16 units.
pub const IMAGE_CAPTION_MAX_LENGTH: usize = 300;
/// Title bound, in UTF-16 units.
pub const IMAGE_TITLE_MAX_LENGTH: usize = 160;
/// A project path is kept up to this length (UTF-16 units); a longer one is dropped.
const IMAGE_PATH_MAX_LENGTH: usize = 1024;

rt::string_enum! {
    /// The image MIME types an inline image may have.
    pub enum ChatImageMimeType {
        Png = "image/png",
        Jpeg = "image/jpeg",
        Webp = "image/webp",
        Gif = "image/gif",
    }
}

/// Every [`ChatImageMimeType`], in the TS order.
pub const CHAT_IMAGE_MIME_TYPES: &[ChatImageMimeType] = ChatImageMimeType::ALL;

/// Whether a string is shaped like a stored attachment id (letters, digits, `_` and `-` only, never a path; the host
/// still resolves it). TS takes `unknown`: for a loosely read value, `value.as_str().is_some_and(is_chat_image_attachment_id)`.
pub fn is_chat_image_attachment_id(value: &str) -> bool {
    todo!()
}

/// One image of an inline image row.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatImageReference {
    /// The thread attachment holding the image's bytes.
    pub attachment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<ChatImageMimeType>,
    /// Pixel size, when the producer knows it.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    /// A one-line caption: `show_image`'s caption, or the prompt a generated image was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// The project file the image was also written to (`generate_image` with a project save), as a host path inside the
    /// workspaces sandbox. Absent when the image lives only with the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// The reference an image-producing call carries: one inline image row. The fields are in the order every producer
/// writes them (`images` first), which is the JSON key order, not the TS interface's.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageToolReference {
    pub images: Vec<ChatImageReference>,
    /// One line above the images (`show_image`'s `title`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `generate_image`: the prompt the model actually used, when it came back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

/// A validated image, or `None` when `value` is not one. An invalid optional field is dropped, the image kept.
pub fn read_chat_image_reference(value: &Value) -> Option<ChatImageReference> {
    todo!()
}

/// A validated reference, or `None` when `value` is not one. Invalid images are skipped; a reference with no valid image
/// is none. At most [`IMAGE_TOOL_MAX_IMAGES`] images are kept.
pub fn read_image_tool_reference(value: &Value) -> Option<ImageToolReference> {
    todo!()
}

/// `reference` as a session-tool result may carry it: its JSON within `SESSION_TOOL_REFERENCE_MAX_BYTES`, which the
/// slimming would otherwise drop whole, leaving a completed call with no image row. Every image producer passes its
/// reference through here. What gives way, in order: the revised prompt, title and captions, shortened step by step and
/// then dropped; then the images' project paths, last image first; and only past that the trailing images. The images'
/// attachment ids, types and sizes stay.
pub fn bound_image_tool_reference(reference: ImageToolReference) -> ImageToolReference {
    todo!()
}

/// Whether two references show the same images the same way.
pub fn image_tool_references_equal(left: &ImageToolReference, right: &ImageToolReference) -> bool {
    left == right
}

/// The canonical item type Codex's own built-in image tool becomes (`runtime_events`).
pub const IMAGE_GENERATION_ITEM_TYPE: &str = "image_generation";

/// The image reference on an activity row, or `None`:
/// - a session-tool `show_image` / `generate_image` call (the ingestion's `data.sessionTool` provenance marker, so a
///   user's same-named server never renders), read through the session tools' one reader, slimmed or not, in every
///   provider's result layout;
/// - a Codex `image_generation` item, whose adapter put the reference on `data.imageRef`.
///
/// The status is the caller's to judge: a failed call carries no reference.
pub fn image_tool_reference_of_activity_payload(payload: &Value) -> Option<ImageToolReference> {
    todo!()
}

// --- Image sources an agent names (tool arguments and Markdown, §6.1 / §9.2) ---

/// The newest image of a chat is `recent:1`; this many back is the limit.
pub const CHAT_IMAGE_RECENT_MAX: i64 = 50;

/// A chat image an agent names without a path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ChatImageSource {
    /// `recent:N`: the Nth most recent image in this chat, pasted by the user or shown/generated in it (`recent:1` is the
    /// latest). Tool arguments only: the daemon resolves it against the calling thread.
    Recent { n: i64 },
    /// `attachment:<id>`: one stored attachment of this chat (an `attachmentId` a tool result returned). Tool arguments
    /// and Markdown image sources.
    Attachment { attachment_id: String },
}

/// The parsed source, or `None` when `value` is not a chat image source (e.g. a path). TS takes `unknown`: for a loosely
/// read value, `value.as_str().and_then(parse_chat_image_source)`.
pub fn parse_chat_image_source(value: &str) -> Option<ChatImageSource> {
    todo!()
}

/// The Markdown an agent writes to show a stored chat image again (`![alt](attachment:<id>)`).
pub fn chat_image_markdown(attachment_id: &str, alt: &str) -> String {
    todo!()
}

// --- Sniffing (an image's type by its magic bytes, and its pixel size) ---

/// What [`sniff_chat_image`] reads off an image's bytes (TS: an inline type). `width` and `height` come together or not
/// at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SniffedChatImage {
    pub mime_type: ChatImageMimeType,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
}

/// The image type by its magic bytes (PNG, JPEG, WebP or GIF) and its pixel size from the headers when they hold one;
/// `None` for anything else, whatever its name says.
pub fn sniff_chat_image(bytes: &[u8]) -> Option<SniffedChatImage> {
    todo!()
}
