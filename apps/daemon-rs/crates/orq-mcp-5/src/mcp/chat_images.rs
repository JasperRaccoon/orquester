//! Port of apps/daemon/src/mcp/chat-images.ts
//!
//! Images in chats (design 2026-11-10 §6.1, §9.3): the one resolver every image-taking tool uses (`show_image`,
//! `generate_image`), and the store that puts an image in the calling chat.
//!
//! An input names an image by `path` or by `ref`, and is read only from:
//! - the workspaces sandbox (`api.fs_root()`), a path taken as `read_file` takes it (`caller_host_path`, relative = from the
//!   chat's working directory);
//! - the CALLING thread's own attachments directory (resolved from the caller's `thread_id`, never from an argument);
//! - the host's temp directories (the daemon's `TMPDIR`, and the one its agents get), where screenshots land;
//! - in a box chat, the chat's own project box: every path is the box's, read there (`box_read_chat_file`);
//! - `ref`: `recent:N` (the Nth newest image of the calling thread: user messages' image attachments and earlier image rows,
//!   newest first) or `attachment:<id>` (one stored attachment of the calling thread).
//!
//! Every path is checked after realpath; the file must be a regular file, a PNG, JPEG, WebP or GIF by its magic bytes (never its
//! extension), and at most `MAX_TURN_IMAGE_BYTES`. Bytes are read and copied, never linked. Another thread's attachments, and the
//! uploads still pending a thread, are refused wherever they sit, a temp directory included.
//!
//! Reachable from the catalog, which the agent host loads: it reaches the daemon only through [`DaemonApi`].
use orq_api_agent_chat_13::api_pkg::agent_chat::ChatImageMimeType;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::ToolCaller;
use rt::Result;
use rt::stream::Bytes;
use serde::{Deserialize, Serialize};

/// The image type by its magic bytes and its pixel size (shared with the Codex adapter's `image_generation` items).
pub use orq_api_agent_chat_13::api_pkg::agent_chat::sniff_chat_image as sniff_image;

/// One image a caller names: exactly one of the two.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatImageInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
}

impl ChatImageInput {
    /// `{path}`.
    pub fn from_path(path: impl Into<String>) -> Self {
        Self { path: Some(path.into()), r#ref: None }
    }

    /// `{ref}`.
    pub fn from_ref(r#ref: impl Into<String>) -> Self {
        Self { path: None, r#ref: Some(r#ref.into()) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChatImage {
    pub bytes: Bytes,
    pub mime_type: ChatImageMimeType,
    /// A file name with the extension of its real type (`shot.png`, `image.jpg`).
    pub name: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// Already a stored attachment of the calling thread (a `ref`): showing it again needs no copy.
    pub attachment_id: Option<String>,
    /// The host path inside the workspaces sandbox it was read from (a project file); absent elsewhere.
    pub path: Option<String>,
}

/// Validate and read every input, in order; nothing partial. Fails with a `ToolError` whose message starts with
/// `<label>[i]: ` (TS's default label is `"images"`).
pub async fn resolve_chat_images(api: &dyn DaemonApi, caller: &ToolCaller, inputs: &[ChatImageInput], label: &str) -> Result<Vec<ResolvedChatImage>> {
    todo!()
}

/// Store an image as an attachment of the caller's thread (the chat upload path) and return its attachment id (TS:
/// `{attachmentId}`).
pub async fn store_chat_image(api: &dyn DaemonApi, caller: &ToolCaller, bytes: Bytes, mime_type: ChatImageMimeType, name: &str) -> Result<String> {
    todo!()
}
