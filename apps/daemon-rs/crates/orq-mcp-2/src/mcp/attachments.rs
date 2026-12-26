//! Port of apps/daemon/src/mcp/attachments.ts
use super::addressing::caller_host_path;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AttachmentRef, MAX_TURN_ATTACHMENTS, MAX_TURN_FILE_BYTES, MAX_TURN_IMAGE_BYTES, SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES, UnknownAttachmentRef,
};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonResponse, UploadAttachmentMeta};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::fs::{FileHandle, ReadStreamOptions, constants, open};
use rt::path::{basename, extname, resolve};
use rt::stream::Readable;
use rt::{base64, console, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zod::z;

/// Attachments one message may carry.
pub const MAX_ATTACHMENTS: usize = MAX_TURN_ATTACHMENTS;

zod::schema! {
    /// One attachment argument; its output reads as an [`AttachmentInput`].
    pub static ATTACHMENT_INPUT_SCHEMA = z::union([
        z::object([("path", z::string().min(1).describe("A file in the workspaces sandbox: absolute, or relative to its root."))]).strict(),
        z::object([
            ("name", z::string().min(1).describe("Its extension sets the type unless mimeType is given.")),
            ("base64", z::string().min(1).describe("File bytes, base64.")),
            ("mimeType", z::string().optional().describe("MIME type override.")),
        ])
        .strict(),
    ]);
}

/// `z.infer<typeof attachmentInputSchema>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttachmentInput {
    /// A sandbox file.
    Path { path: String },
    /// The bytes themselves.
    #[serde(rename_all = "camelCase")]
    Inline {
        name: String,
        base64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

/// `extname(name).slice(1).toLowerCase()`.
fn extension(name: &str) -> String {
    extname(name).trim_start_matches('.').to_lowercase()
}

fn guess_mime(name: &str) -> Option<&'static str> {
    Some(match extension(name).as_str() {
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" => "text/html",
        "xml" => "application/xml",
        "js" => "text/javascript",
        "ts" => "text/typescript",
        "py" => "text/x-python",
        _ => return None,
    })
}

/// Where a validated attachment's bytes come from.
enum Body {
    /// The open file, whose first `size` bytes were validated.
    File { handle: FileHandle, size: i64 },
    Inline(Vec<u8>),
}

/// A validated attachment: its upload meta, and its bytes, made a stream only when it is sent.
struct Prepared {
    meta: UploadAttachmentMeta,
    body: Body,
}

impl Body {
    /// Exactly the validated bytes, even if the file grew since (`end` is inclusive, so an empty file needs its own stream). The
    /// handle is not the stream's to close: `upload_inline_attachments` does, once the upload is over.
    fn into_stream(self) -> Readable {
        match self {
            Self::Inline(bytes) => Readable::from_chunks([bytes]),
            Self::File { size: 0, .. } => Readable::from_chunks(Vec::<Vec<u8>>::new()),
            Self::File { handle, size } => {
                let options = ReadStreamOptions { start: Some(0), end: Some(size - 1), no_auto_close: true, ..Default::default() };
                Readable::clone(&handle.create_read_stream(options))
            }
        }
    }
}

/// `new ToolError("INVALID_ARGUMENT", "attachments[<index>]<rest>")`.
fn invalid(index: usize, rest: &str) -> ToolError {
    ToolError::new("INVALID_ARGUMENT", format!("attachments[{index}]{rest}"))
}

async fn prepare_path(api: &dyn DaemonApi, path: &str, index: usize, caller: Option<&ThreadCaller>) -> rt::Result<Prepared> {
    // A relative path is taken under the sandbox root, as read_file's is, never under the daemon's cwd, and a Windows box chat's
    // spelling mapped first (`caller_host_path`). The check realpaths the deepest EXISTING ancestor, so it never signals a missing
    // file: open() below does.
    let target = resolve(&[&api.fs_root(), &caller_host_path(caller, path, &api.fs_root())?]);
    let real = assert_inside_fs_root(&api.fs_root(), &target).await.map_err(|error| {
        if error.is::<FsSandboxError>() {
            ToolError::new("PATH_NOT_ALLOWED", format!("attachments[{index}]: path is not allowed (outside the sandbox).")).into()
        } else {
            error
        }
    })?;
    // Opened while validating: that proves it readable, and fstat sizes the very file that will be sent. O_NONBLOCK keeps a FIFO
    // from parking a thread until a writer appears (fstat refuses it below); a regular file ignores the flag.
    let handle = open(&real, constants::O_RDONLY | constants::O_NONBLOCK).await.map_err(|error| {
        invalid(index, if matches!(error.code(), Some("ENOENT" | "ENOTDIR")) { ": file not found." } else { ": file could not be read." })
    })?;
    match validate_file(&handle, &target, index).await {
        Ok((name, size)) => {
            let r#type = guess_mime(&name).map(str::to_owned);
            Ok(Prepared { meta: UploadAttachmentMeta { name, r#type }, body: Body::File { handle, size } })
        }
        Err(error) => {
            let _ = handle.close().await; // a failed close must not replace the refusal
            Err(error)
        }
    }
}

/// The opened file's name and size, when it may be sent.
async fn validate_file(handle: &FileHandle, target: &str, index: usize) -> rt::Result<(String, i64)> {
    let st = handle.stat().await?;
    if !st.is_file() {
        return Err(invalid(index, ": not a regular file.").into());
    }
    let name = basename(target);
    check_size(&name, None, st.size, index)?;
    Ok((name, st.size))
}

fn prepare_inline(name: &str, base64: &str, mime_type: Option<&str>, index: usize) -> Result<Prepared, ToolError> {
    let clean: String = base64.chars().filter(|c| !str16::is_whitespace(*c)).collect();
    // `clean.replace(/={1,2}$/, "")`
    let data = clean.strip_suffix("==").or_else(|| clean.strip_suffix('=')).unwrap_or(&clean);
    // Some data, only the base64 alphabet, never 4n+1 data characters, and padding only ever up to a multiple of 4.
    let alphabet = data.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    if data.is_empty() || !alphabet || data.len() % 4 == 1 || (data.len() != clean.len() && !clean.len().is_multiple_of(4)) {
        return Err(invalid(index, ": base64 is empty or malformed."));
    }
    let bytes = base64::decode(&clean);
    // The host trims and lower-cases; blank = absent.
    let given = mime_type.map(|mime| str16::trim(mime).to_lowercase()).filter(|mime| !mime.is_empty());
    let r#type = given.or_else(|| guess_mime(name).map(str::to_owned));
    check_size(name, r#type.as_deref(), bytes.len() as i64, index)?;
    Ok(Prepared { meta: UploadAttachmentMeta { name: name.to_owned(), r#type }, body: Body::Inline(bytes) })
}

fn check_size(name: &str, r#type: Option<&str>, size: i64, index: usize) -> Result<(), ToolError> {
    let is_image = r#type.is_some_and(|mime| SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES.contains(&mime))
        || matches!(extension(name).as_str(), "gif" | "jpg" | "jpeg" | "png" | "webp");
    let (cap, what) = if is_image { (MAX_TURN_IMAGE_BYTES, "images") } else { (MAX_TURN_FILE_BYTES, "files") };
    if size > cap {
        return Err(invalid(index, &format!(" \"{name}\" is {size} bytes; {what} are capped at {} MiB.", cap / (1024 * 1024))));
    }
    Ok(())
}

/// A send-phase refusal, re-worded to name the attachment it refused (code and detail unchanged), as validation does.
fn at_index(index: usize, error: &ToolError) -> rt::Error {
    ToolError { code: error.code.clone(), message: format!("attachments[{index}]: {}", error.message), detail: error.detail.clone() }.into()
}

/// The host's answer as a reference; `None` when it is no object with an `id`. TS checks nothing more and only casts the rest, so an
/// odd or missing field elsewhere still yields a reference.
fn attachment_ref(value: Value) -> Option<AttachmentRef> {
    let id = value.as_object()?.get("id")?.as_str()?.to_owned();
    Some(json::from_value(value.clone()).unwrap_or_else(|_| {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        AttachmentRef::Unknown(UnknownAttachmentRef {
            r#type: text("type").unwrap_or_else(|| "unknown".to_owned()),
            id,
            name: text("name").unwrap_or_default(),
            mime_type: text("mimeType"),
            size_bytes: value.get("sizeBytes").and_then(Value::as_i64),
        })
    }))
}

/// [`upload_inline_attachments`]'s options.
#[derive(Clone, Copy, Default)]
pub struct UploadInlineAttachmentsOptions<'a> {
    /// Default [`MAX_ATTACHMENTS`].
    pub max: Option<usize>,
    /// The calling chat, whose own path spelling is mapped (`caller_host_path`); `None` for an external caller too.
    pub caller: Option<&'a ThreadCaller>,
}

/// Validate every attachment, then upload them in order; nothing is uploaded unless all validate (spec §8). A path attachment is
/// opened while validating and streamed from that handle when sent (§8.3); every handle is closed on the way out, whether the call
/// succeeds, fails validation or is refused by the host. Every refusal is a `ToolError` that starts with `attachments[<i>]` (a
/// send-phase one too), so a caller batching several lists (`answer_question`) can point back.
pub async fn upload_inline_attachments(
    api: &dyn DaemonApi,
    session_id: &str,
    inputs: &[AttachmentInput],
    opts: UploadInlineAttachmentsOptions<'_>,
) -> rt::Result<Vec<AttachmentRef>> {
    let max = opts.max.unwrap_or(MAX_ATTACHMENTS);
    if inputs.len() > max {
        return Err(ToolError::new("INVALID_ARGUMENT", format!("At most {max} attachments per message.")).into());
    }
    let mut handles = Vec::new();
    let refs = prepare_and_send(api, session_id, inputs, opts.caller, &mut handles).await;
    rt::promise::all_settled(handles.iter().map(FileHandle::close)).await;
    refs
}

/// The work of [`upload_inline_attachments`], which closes every one of `handles` after it.
async fn prepare_and_send(
    api: &dyn DaemonApi,
    session_id: &str,
    inputs: &[AttachmentInput],
    caller: Option<&ThreadCaller>,
    handles: &mut Vec<FileHandle>,
) -> rt::Result<Vec<AttachmentRef>> {
    let mut prepared = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let p = match input {
            AttachmentInput::Path { path } => prepare_path(api, path, index, caller).await?,
            AttachmentInput::Inline { name, base64, mime_type } => prepare_inline(name, base64, mime_type.as_deref(), index)?,
        };
        if let Body::File { handle, .. } = &p.body {
            handles.push(handle.clone());
        }
        prepared.push(p);
    }
    let mut refs = Vec::with_capacity(prepared.len());
    for (index, Prepared { meta, body }) in prepared.into_iter().enumerate() {
        let res = api.upload_attachment(session_id, meta, body.into_stream()).await.map_err(|error| {
            // InjectDaemonApi answers instead of failing, but any seam may reject. A coded refusal keeps its code; anything else is
            // the host being unreachable, its text (which can name a host path) logged here and never returned.
            if let Some(refusal) = error.downcast_ref::<ToolError>() {
                return at_index(index, refusal);
            }
            console::error(&format!("[mcp] attachment upload failed {error:?}"));
            at_index(index, &ToolError::new("HOST_UNAVAILABLE", "Attachment upload failed."))
        })?;
        if res.status >= 400 {
            let refused = DaemonResponse { status: res.status, body: res.value };
            return Err(at_index(index, &daemon_error(&refused, Some(("HOST_UNAVAILABLE", "Attachment upload failed.")))));
        }
        let Some(attachment) = attachment_ref(res.value) else {
            return Err(at_index(index, &ToolError::new("INTERNAL", "the host did not return an attachment reference.")));
        };
        refs.push(attachment);
    }
    Ok(refs)
}
