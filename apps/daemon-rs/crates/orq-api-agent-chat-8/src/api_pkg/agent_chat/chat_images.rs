//! Port of packages/api/src/agent-chat/chat-images.ts
//!
//! Images shown inline in a chat. Three producers put an image in front of the user as an inline
//! image row:
//! - the session tool `show_image` (any image file the agent points at);
//! - the session tool `generate_image`;
//! - Codex's own built-in image tool, an `image_generation` item.
//!
//! Each image is a stored attachment of the thread; the row reads it back through the attachment read-back route. The
//! reference travels as the session-tool reference key `imageRef` (kept by the slimming, `session_tools`), or, for a
//! Codex item, as `data.imageRef` on the `image_generation` item.
//!
//! Where TS takes an `unknown`, `undefined` is `Value::Null` here: the same answer.

use orq_api_1::api_pkg::agent_chat::session_tools::{SESSION_TOOL_REFERENCE_MAX_BYTES, session_tool_name_of_data, session_tool_references};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

/// The session tool that shows image files the agent points at.
pub const SHOW_IMAGE_TOOL_NAME: &str = "show_image";
/// The session tool that generates or edits an image with GPT Image.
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

/// The file extension of a type, without its dot; TS's `CHAT_IMAGE_EXTENSIONS`.
pub const fn chat_image_extension(mime_type: ChatImageMimeType) -> &'static str {
    match mime_type {
        ChatImageMimeType::Png => "png",
        ChatImageMimeType::Jpeg => "jpg",
        ChatImageMimeType::Webp => "webp",
        ChatImageMimeType::Gif => "gif",
    }
}

const ATTACHMENT_ID_MAX_LENGTH: usize = 256;

/// Whether a string is shaped like a stored attachment id (letters, digits, `_` and `-` only, never a path; the host
/// still resolves it). TS takes `unknown`: for a loosely read value, `value.as_str().is_some_and(is_chat_image_attachment_id)`.
pub fn is_chat_image_attachment_id(value: &str) -> bool {
    rt::str16::len(value) <= ATTACHMENT_ID_MAX_LENGTH && rt::re!(r"^[A-Za-z0-9_]+(?:-[A-Za-z0-9_]+)*$").test(value)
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

/// The reference an image-producing call carries: one inline image row.
#[derive(Clone, Debug, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageToolReference {
    pub images: Vec<ChatImageReference>,
    /// One line above the images (`show_image`'s `title`).
    pub title: Option<String>,
    /// `generate_image`: the prompt the model actually used, when it came back.
    pub revised_prompt: Option<String>,
    /// Not in the JSON, only its key order: [`bound_image_tool_reference`] shortened this one, and TS builds it anew then.
    #[serde(skip)]
    pub shortened: bool,
}

/// The key order is the one each TS producer builds the object in, not the interface's: `images` first and an image's
/// `path` last; in a shortened reference `title` first and an image's `caption` last.
impl Serialize for ImageToolReference {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Whole<'a> {
            images: &'a [ChatImageReference],
            #[serde(skip_serializing_if = "Option::is_none")]
            title: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            revised_prompt: Option<&'a str>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Shortened<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            title: Option<&'a str>,
            images: Vec<ShortenedImage<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            revised_prompt: Option<&'a str>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ShortenedImage<'a> {
            attachment_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            mime_type: Option<ChatImageMimeType>,
            #[serde(skip_serializing_if = "Option::is_none")]
            width: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            height: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            path: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            caption: Option<&'a str>,
        }
        let (title, revised_prompt) = (self.title.as_deref(), self.revised_prompt.as_deref());
        if !self.shortened {
            return Whole { images: &self.images, title, revised_prompt }.serialize(serializer);
        }
        let images = self.images.iter().map(|image| ShortenedImage {
            attachment_id: &image.attachment_id,
            mime_type: image.mime_type,
            width: image.width,
            height: image.height,
            path: image.path.as_deref(),
            caption: image.caption.as_deref(),
        });
        Shortened { title, images: images.collect(), revised_prompt }.serialize(serializer)
    }
}

/// The text on one line, cut to `max` UTF-16 units; `None` for anything but a string with something in it.
fn one_line(value: Option<&Value>, max: usize) -> Option<String> {
    one_line_of(value?.as_str()?, max)
}

fn one_line_of(value: &str, max: usize) -> Option<String> {
    let text = rt::re!(r"[\u0000-\u001f\u007f\s]+", "g").replace(value, " ");
    let text = rt::str16::trim(&text);
    if text.is_empty() {
        return None;
    }
    Some(if rt::str16::len(text) > max { format!("{}…", &text[..rt::str16::byte_index(text, max - 1)]) } else { text.to_owned() })
}

fn dimension(value: Option<&Value>) -> Option<i64> {
    rt::json::int(value?).filter(|value| (1..=100_000).contains(value))
}

/// A validated image, or `None` when `value` is not one. An invalid optional field is dropped, the image kept.
pub fn read_chat_image_reference(value: &Value) -> Option<ChatImageReference> {
    let record = value.as_object()?;
    let attachment_id = record.get("attachmentId")?.as_str().filter(|id| is_chat_image_attachment_id(id))?;
    let size = dimension(record.get("width")).zip(dimension(record.get("height")));
    let path = record.get("path").and_then(Value::as_str);
    let path = path.filter(|path| !path.is_empty() && rt::str16::len(path) <= IMAGE_PATH_MAX_LENGTH && !rt::re!(r"[\u0000-\u001f]").test(path));
    Some(ChatImageReference {
        attachment_id: attachment_id.to_owned(),
        mime_type: record.get("mimeType").and_then(Value::as_str).and_then(ChatImageMimeType::from_name),
        width: size.map(|(width, _)| width),
        height: size.map(|(_, height)| height),
        caption: one_line(record.get("caption"), IMAGE_CAPTION_MAX_LENGTH),
        path: path.map(str::to_owned),
    })
}

/// A validated reference, or `None` when `value` is not one. Invalid images are skipped; a reference with no valid image
/// is none. At most [`IMAGE_TOOL_MAX_IMAGES`] images are kept.
pub fn read_image_tool_reference(value: &Value) -> Option<ImageToolReference> {
    let record = value.as_object()?;
    let images: Vec<ChatImageReference> = record.get("images")?.as_array()?.iter().filter_map(read_chat_image_reference).take(IMAGE_TOOL_MAX_IMAGES).collect();
    if images.is_empty() {
        return None;
    }
    Some(ImageToolReference {
        images,
        title: one_line(record.get("title"), IMAGE_TITLE_MAX_LENGTH),
        revised_prompt: one_line(record.get("revisedPrompt"), IMAGE_CAPTION_MAX_LENGTH * 4),
        shortened: false,
    })
}

/// Whether the reference's JSON is within the slimming's bound, in UTF-8 bytes.
fn reference_fits(reference: &ImageToolReference) -> bool {
    rt::json::stringify(reference).len() <= SESSION_TOOL_REFERENCE_MAX_BYTES
}

/// `text` cut to at most `max` code points, with an ellipsis when cut; `None` at 0.
fn clip_code_points(text: Option<&str>, max: usize) -> Option<String> {
    let text = text.filter(|_| max > 0)?;
    Some(if text.chars().count() > max { text.chars().take(max - 1).chain(['…']).collect() } else { text.to_owned() })
}

/// `reference` as a session-tool result may carry it: its JSON within `SESSION_TOOL_REFERENCE_MAX_BYTES`, which the
/// slimming would otherwise drop whole, leaving a completed call with no image row. Every image producer passes its
/// reference through here. What gives way, in order: the revised prompt, title and captions, shortened step by step and
/// then dropped; then the images' project paths, last image first; and only past that the trailing images. The images'
/// attachment ids, types and sizes stay.
pub fn bound_image_tool_reference(reference: ImageToolReference) -> ImageToolReference {
    if reference_fits(&reference) {
        return reference;
    }
    let mut out = ImageToolReference { shortened: true, ..reference.clone() };
    for max in [400, 200, 100, 50, 20, 0] {
        out.revised_prompt = clip_code_points(reference.revised_prompt.as_deref(), max);
        out.title = clip_code_points(reference.title.as_deref(), max);
        for (image, original) in out.images.iter_mut().zip(&reference.images) {
            image.caption = clip_code_points(original.caption.as_deref(), max);
        }
        if reference_fits(&out) {
            return out;
        }
    }
    for index in (0..out.images.len()).rev() {
        if out.images.get_mut(index).and_then(|image| image.path.take()).is_some() && reference_fits(&out) {
            return out;
        }
    }
    // No real producer gets here.
    while out.images.len() > 1 && !reference_fits(&out) {
        out.images.pop();
    }
    out
}

/// Whether two references show the same images the same way.
pub fn image_tool_references_equal(left: &ImageToolReference, right: &ImageToolReference) -> bool {
    left.title == right.title && left.revised_prompt == right.revised_prompt && left.images == right.images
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
    let record = payload.as_object()?;
    let data = record.get("data")?;
    let fields = data.as_object()?;
    if let Some(tool) = session_tool_name_of_data(data) {
        if !IMAGE_TOOL_NAMES.contains(&tool) {
            return None;
        }
        return read_image_tool_reference(session_tool_references(fields, &[IMAGE_TOOL_REFERENCE_KEY])?.get(IMAGE_TOOL_REFERENCE_KEY)?);
    }
    if record.get("itemType").and_then(Value::as_str) == Some(IMAGE_GENERATION_ITEM_TYPE) {
        return read_image_tool_reference(fields.get(IMAGE_TOOL_REFERENCE_KEY)?);
    }
    None
}

// --- Image sources an agent names (tool arguments and Markdown) ---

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
    let text = rt::str16::trim(value);
    if let Some(recent) = rt::re!(r"^recent:([1-9][0-9]{0,2})$").exec(text) {
        let n = rt::num::number(recent.str(1)) as i64;
        return (n <= CHAT_IMAGE_RECENT_MAX).then_some(ChatImageSource::Recent { n });
    }
    let attachment_id = text.strip_prefix("attachment:").filter(|id| is_chat_image_attachment_id(id))?;
    Some(ChatImageSource::Attachment { attachment_id: attachment_id.to_owned() })
}

/// The Markdown an agent writes to show a stored chat image again (`![alt](attachment:<id>)`).
pub fn chat_image_markdown(attachment_id: &str, alt: &str) -> String {
    let label = one_line_of(alt, 120);
    let label = rt::re!(r"[[\]\\]", "g").replace(label.as_deref().unwrap_or("image"), "");
    format!("![{label}](attachment:{attachment_id})")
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

/// The byte at `at`; every caller has checked the length.
fn byte(b: &[u8], at: usize) -> i64 {
    b.get(at).copied().unwrap_or(0).into()
}
fn u16be(b: &[u8], at: usize) -> i64 {
    (byte(b, at) << 8) | byte(b, at + 1)
}
fn u16le(b: &[u8], at: usize) -> i64 {
    byte(b, at) | (byte(b, at + 1) << 8)
}
fn u24le(b: &[u8], at: usize) -> i64 {
    u16le(b, at) | (byte(b, at + 2) << 16)
}
fn u32be(b: &[u8], at: usize) -> i64 {
    (u16be(b, at) << 16) | u16be(b, at + 2)
}
fn ascii(b: &[u8], at: usize, text: &[u8]) -> bool {
    b.get(at..at + text.len()) == Some(text)
}

/// Both dimensions when both are plausible pixel counts, else neither.
fn size(width: i64, height: i64) -> Option<(i64, i64)> {
    let ok = |value: i64| (1..=100_000).contains(&value);
    (ok(width) && ok(height)).then_some((width, height))
}

fn jpeg_size(b: &[u8]) -> Option<(i64, i64)> {
    let mut at = 2;
    while at + 9 < b.len() {
        if byte(b, at) != 0xff {
            return None;
        }
        let marker = byte(b, at + 1);
        // Fill byte.
        if marker == 0xff {
            at += 1;
            continue;
        }
        // Markers without a length: TEM, RST0-7, SOI, EOI.
        if marker == 0x01 || (0xd0..=0xd9).contains(&marker) {
            at += 2;
            continue;
        }
        let length = u16be(b, at + 2);
        if length < 2 {
            return None;
        }
        // SOF0-SOF15 carry the frame size; C4 (DHT), C8 (JPG) and CC (DAC) share the range but are not frames.
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return size(u16be(b, at + 7), u16be(b, at + 5));
        }
        at += 2 + length as usize;
    }
    None
}

fn webp_size(b: &[u8]) -> Option<(i64, i64)> {
    if b.len() < 30 {
        return None;
    }
    if ascii(b, 12, b"VP8 ") && ascii(b, 23, &[0x9d, 0x01, 0x2a]) {
        return size(u16le(b, 26) & 0x3fff, u16le(b, 28) & 0x3fff);
    }
    if ascii(b, 12, b"VP8L") && byte(b, 20) == 0x2f {
        let bits = u24le(b, 21) | (byte(b, 24) << 24);
        return size((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1);
    }
    if ascii(b, 12, b"VP8X") {
        return size(u24le(b, 24) + 1, u24le(b, 27) + 1);
    }
    None
}

/// The image type by its magic bytes (PNG, JPEG, WebP or GIF) and its pixel size from the headers when they hold one;
/// `None` for anything else, whatever its name says.
pub fn sniff_chat_image(bytes: &[u8]) -> Option<SniffedChatImage> {
    let b = bytes;
    let (mime_type, size) = if ascii(b, 0, b"\x89PNG\r\n\x1a\n") {
        (ChatImageMimeType::Png, if b.len() >= 24 && ascii(b, 12, b"IHDR") { size(u32be(b, 16), u32be(b, 20)) } else { None })
    } else if ascii(b, 0, &[0xff, 0xd8, 0xff]) {
        (ChatImageMimeType::Jpeg, jpeg_size(b))
    } else if ascii(b, 0, b"RIFF") && ascii(b, 8, b"WEBP") {
        (ChatImageMimeType::Webp, webp_size(b))
    } else if ascii(b, 0, b"GIF87a") || ascii(b, 0, b"GIF89a") {
        (ChatImageMimeType::Gif, if b.len() >= 10 { size(u16le(b, 6), u16le(b, 8)) } else { None })
    } else {
        return None;
    };
    Some(SniffedChatImage { mime_type, width: size.map(|(width, _)| width), height: size.map(|(_, height)| height) })
}

#[cfg(test)]
#[path = "chat_images_test.rs"]
mod chat_images_test;
