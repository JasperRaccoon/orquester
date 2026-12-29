//! Port of apps/daemon/src/mcp/chat-images.ts
//!
//! Images in chats: the one resolver every image-taking tool uses (`show_image`,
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
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ChatImageMimeType, ChatImageSource, MAX_TURN_IMAGE_BYTES, THREAD_HISTORY_MAX_TURNS, ThreadHistoryBounds, ThreadItem, ThreadMessageRole,
    agent_chat_routes, chat_image_extension, image_tool_reference_of_activity_payload, parse_chat_image_source, sniff_chat_image, started_turns,
};
use orq_config_3::config_pkg::{agent_chat_pending_attachments_dir, agent_chat_threads_dir};
use orq_contracts_1::mcp::daemon_api_contract::{
    ChatImageRoots, DaemonApi, DaemonMethod, DaemonOperationOptions, DaemonRequestOptions, DaemonResponse, UploadAttachmentMeta,
};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_2::mcp::addressing::caller_host_path;
use orq_mcp_4::mcp::reads::read_thread;
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use rt::fs::constants::{O_NOFOLLOW, O_NONBLOCK, O_RDONLY};
use rt::path::{basename, basename_ext, extname, is_absolute, relative, resolve};
use rt::stream::{Bytes, Readable};
use rt::{Error, Result, console, fs, json, promise, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// How many pages of older history `recent:N` reads past the retained window before giving up.
const RECENT_HISTORY_PAGES: usize = 5;
const CAP_MIB: i64 = MAX_TURN_IMAGE_BYTES / (1024 * 1024);

fn invalid(message: impl Into<String>) -> Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

fn not_allowed() -> Error {
    ToolError::new("PATH_NOT_ALLOWED", "path is not allowed: only the workspaces, this chat's attachments and the temp folders.").into()
}

fn not_found() -> Error {
    invalid("file not found.")
}

fn too_large(size: Option<i64>) -> Error {
    let what = size.map_or_else(|| "the image is too large".to_owned(), |size| format!("the image is {size} bytes"));
    invalid(format!("{what}; images are capped at {CAP_MIB} MiB."))
}

fn chat_thread(caller: &ToolCaller) -> Result<&ThreadCaller> {
    caller.thread().ok_or_else(|| ToolError::new("PERMISSION_DENIED", "Chat images belong to an agent chat.").into())
}

fn is_missing(error: &Error) -> bool {
    matches!(error.code(), Some("ENOENT" | "ENOTDIR"))
}

/// `child` is `parent` or inside it (both absolute and normalized).
fn inside(parent: &str, child: &str) -> bool {
    let rel = relative(parent, child);
    rel.is_empty() || (!rel.starts_with("..") && !is_absolute(&rel))
}

/// What a resolved image says of where it came from.
#[derive(Default)]
struct Origin {
    attachment_id: Option<String>,
    path: Option<String>,
}

/// `bytes` as an image named after `name` with its real type's extension, or the refusal.
fn as_image(bytes: Bytes, name: &str, origin: Origin) -> Result<ResolvedChatImage> {
    let Some(sniffed) = sniff_chat_image(&bytes) else { return Err(invalid("not a PNG, JPEG, WebP or GIF image.")) };
    let stem = rt::re!(r"[\u0000-\u001f\u007f/\\]+", "g").replace(&basename_ext(name, &extname(name)), " ");
    let stem = str16::slice(str16::trim(&stem), 0, 100);
    let stem = if stem.is_empty() { "image" } else { &*stem };
    Ok(ResolvedChatImage {
        bytes,
        name: format!("{stem}.{}", chat_image_extension(sniffed.mime_type)),
        mime_type: sniffed.mime_type,
        width: sniffed.width,
        height: sniffed.height,
        attachment_id: origin.attachment_id,
        path: origin.path,
    })
}

// Reading

/// A realpath'd regular file read whole: never a FIFO or device, never past the cap, never through a final symlink.
async fn read_image_file(real: &str, name: &str, origin: Origin) -> Result<ResolvedChatImage> {
    let unreadable = || invalid("file could not be read.");
    let handle = fs::open(real, O_RDONLY | O_NONBLOCK | O_NOFOLLOW).await.map_err(|error| match error.code() {
        _ if is_missing(&error) => not_found(),
        Some("ELOOP") => not_allowed(),
        _ => unreadable(),
    })?;
    let read = async {
        let st = handle.stat().await?;
        if !st.is_file() {
            return Err(invalid("not a regular file."));
        }
        if st.size > MAX_TURN_IMAGE_BYTES {
            return Err(too_large(Some(st.size)));
        }
        let mut buffer = vec![0; st.size as usize];
        let mut filled = 0;
        while filled < buffer.len() {
            let bytes_read = handle.read(&mut buffer[filled..], Some(filled as i64)).await?;
            if bytes_read == 0 {
                break;
            }
            filled += bytes_read;
        }
        buffer.truncate(filled);
        as_image(buffer.into(), name, origin)
    }
    .await;
    let _ = handle.close().await;
    read.map_err(|error| if error.is::<ToolError>() { error } else { unreadable() })
}

/// The roots a host path may resolve into, realpath'd (a root that does not exist is none), and the directories no path may resolve
/// into unless it is inside the caller's own attachments: every agent thread's directory and the pending uploads, from the appdir
/// itself, never derived from the caller's directory, which may not exist yet.
struct HostRoots {
    lexical: Vec<String>,
    sandbox: Option<String>,
    attachments: Option<String>,
    guarded: IndexSet<String>,
    temp: Vec<String>,
}

async fn host_roots(api: &dyn DaemonApi, thread_id: &str) -> HostRoots {
    async fn real(path: String) -> Option<String> {
        if path.is_empty() { None } else { fs::realpath(&path).await.ok() }
    }
    let ChatImageRoots { attachments_dir, temp_dirs, app_dir } = api.optional().chat_image_roots.map(|roots| roots(thread_id)).unwrap_or_default();
    let fs_root = api.fs_root();
    let guarded_dirs = match json::non_empty(app_dir.as_deref()) {
        Some(app_dir) => vec![agent_chat_threads_dir(app_dir), agent_chat_pending_attachments_dir(app_dir)],
        None => Vec::new(),
    };
    let dirs = [&fs_root, &attachments_dir].into_iter().chain(&guarded_dirs).chain(&temp_dirs).cloned();
    let mut reals = promise::all_settled(dirs.map(real)).await.into_iter();
    let (sandbox, attachments) = (reals.next().flatten(), reals.next().flatten());
    let real_guarded: Vec<String> = reals.by_ref().take(guarded_dirs.len()).flatten().collect();
    HostRoots {
        sandbox,
        attachments,
        // A directory not made yet holds nothing real; its lexical path still guards a symlink made later.
        guarded: guarded_dirs.iter().map(|dir| resolve(&[dir])).chain(real_guarded).collect(),
        temp: reals.flatten().collect(),
        lexical: [fs_root, attachments_dir].into_iter().chain(temp_dirs).filter(|path| !path.is_empty()).collect(),
    }
}

async fn read_host_path(api: &dyn DaemonApi, caller: &ThreadCaller, raw: &str) -> Result<ResolvedChatImage> {
    if raw.contains('\0') {
        return Err(invalid("path is not a usable path."));
    }
    // As read_file takes it: a box's spelling mapped first, a relative path from the chat's working directory.
    let cwd = if caller.cwd.is_empty() { "/" } else { &caller.cwd };
    let target = resolve(&[&caller_host_path(Some(caller), raw, cwd)?]);
    let roots = host_roots(api, &caller.thread_id).await;
    let allowed: Vec<&String> = roots.sandbox.iter().chain(&roots.attachments).chain(&roots.temp).collect();
    let real = match fs::realpath(&target).await {
        Ok(real) => real,
        // Missing: "not found" only where a file could be shown from, so no other path is probed.
        Err(_) if !roots.lexical.iter().chain(allowed).any(|root| inside(&resolve(&[root]), &target)) => return Err(not_allowed()),
        Err(error) if is_missing(&error) => return Err(not_found()),
        Err(_) => return Err(invalid("file could not be read.")),
    };
    if !allowed.iter().any(|root| inside(root, &real)) {
        return Err(not_allowed());
    }
    // Another thread's attachments and the pending uploads never, wherever they sit (a temp directory set above the appdir, an appdir
    // inside the workspaces), whether or not this chat has an attachments directory yet.
    let own = roots.attachments.as_deref().is_some_and(|dir| inside(dir, &real));
    if !own && roots.guarded.iter().any(|dir| inside(dir, &real)) {
        return Err(not_allowed());
    }
    let in_sandbox = roots.sandbox.as_deref().is_some_and(|dir| inside(dir, &real));
    read_image_file(&real, &basename(&real), Origin { path: in_sandbox.then(|| real.clone()), ..Default::default() }).await
}

async fn read_box_path(api: &dyn DaemonApi, raw: &str) -> Result<ResolvedChatImage> {
    let Some(box_read_chat_file) = api.optional().box_read_chat_file else {
        return Err(ToolError::new("UNAVAILABLE", "This chat runs in a box, and its files cannot be read here.").into());
    };
    match box_read_chat_file(raw.to_owned(), MAX_TURN_IMAGE_BYTES, DaemonOperationOptions::default()).await? {
        Ok(file) => as_image(file.bytes, raw.rsplit(['\\', '/']).next().unwrap_or("image"), Origin::default()),
        Err(refusal) => Err(match refusal.code.as_str() {
            "TOO_LARGE" => too_large(None),
            "NOT_FOUND" => not_found(),
            _ => ToolError::new(refusal.code, refusal.message).into(),
        }),
    }
}

/// One stored attachment of the calling thread, from its own directory only (never the shared pending one).
async fn read_attachment(api: &dyn DaemonApi, thread_id: &str, attachment_id: &str, name: Option<&str>) -> Result<ResolvedChatImage> {
    let missing = || invalid(format!("no attachment \"{attachment_id}\" in this chat."));
    let path = match api.optional().chat_attachment_path {
        Some(chat_attachment_path) => chat_attachment_path(thread_id.to_owned(), attachment_id.to_owned()).await?,
        None => None,
    };
    let path = path.ok_or_else(missing)?;
    let roots = host_roots(api, thread_id).await;
    let real = fs::realpath(&path).await.map_err(|_| missing())?;
    if !roots.attachments.is_some_and(|dir| inside(&dir, &real)) {
        return Err(missing());
    }
    read_image_file(&real, name.unwrap_or("image"), Origin { attachment_id: Some(attachment_id.to_owned()), ..Default::default() }).await
}

// recent:N

#[derive(Clone)]
struct ChatImageAt {
    attachment_id: String,
    name: Option<String>,
}

/// A row's images in the order it shows them: a user message's image attachments, an image row's images.
fn images_of_item(item: &ThreadItem) -> Vec<ChatImageAt> {
    match item {
        ThreadItem::Message(message) if message.role != ThreadMessageRole::User => Vec::new(),
        ThreadItem::Message(message) => {
            // By its `type` as spelled: an image missing another field is still this chat's image.
            let images = message.attachments.iter().flatten().filter(|attachment| attachment.attachment_type() == "image");
            images.map(|image| ChatImageAt { attachment_id: image.id().to_owned(), name: Some(image.name().to_owned()) }).collect()
        }
        ThreadItem::Activity(activity) => {
            let images = image_tool_reference_of_activity_payload(&activity.payload).map(|reference| reference.images).unwrap_or_default();
            images.into_iter().map(|image| ChatImageAt { attachment_id: image.attachment_id, name: None }).collect()
        }
    }
}

/// Why older images may exist that a walk did not find.
#[derive(Clone, Copy)]
enum Unread {
    /// The host's index could not serve the history.
    Unavailable,
    /// [`RECENT_HISTORY_PAGES`] ran out.
    Limit,
}

/// [`recent_images`]' answer.
struct RecentImages {
    /// Newest first.
    images: Vec<ChatImageAt>,
    /// `None`: `images` is all there is, or all asked for.
    unread: Option<Unread>,
}

/// The newest `n` images of the rows taken, newest first, each row and each image once.
struct RecentWalk {
    n: usize,
    found: Vec<ChatImageAt>,
    seen_images: IndexSet<String>,
    seen_rows: IndexSet<String>,
}

impl RecentWalk {
    fn full(&self) -> bool {
        self.found.len() >= self.n
    }

    /// The walk's answer; `unread` counts only while it found fewer than asked.
    fn ended(self, unread: Option<Unread>) -> RecentImages {
        RecentImages { unread: unread.filter(|_| !self.full()), images: self.found }
    }

    fn take(&mut self, items: &[ThreadItem]) {
        for item in items.iter().rev() {
            if self.full() {
                return;
            }
            if !self.seen_rows.insert(item.id().to_owned()) || item.agent_id().is_some() {
                continue;
            }
            for image in images_of_item(item).into_iter().rev() {
                if self.full() {
                    return;
                }
                if self.seen_images.insert(image.attachment_id.clone()) {
                    self.found.push(image);
                }
            }
        }
    }
}

/// The calling thread's newest `n` images, newest first: its retained window, then pages of older history while the window holds fewer
/// (each row once: a page may repeat a few window rows). A subagent's rows are not the chat's.
async fn recent_images(api: &dyn DaemonApi, thread_id: &str, n: usize) -> Result<RecentImages> {
    let mut recent = RecentWalk { n, found: Vec::new(), seen_images: IndexSet::new(), seen_rows: IndexSet::new() };
    let snapshot = read_thread(api, thread_id).await?;
    recent.take(&snapshot.items);
    // Without an index, or with one that has not caught up with this thread, `has_older: false` means "unknown".
    let behind = |bounds: &ThreadHistoryBounds| !bounds.has_older && bounds.total_turns < started_turns(&snapshot.turns).len() as i64;
    if snapshot.history.as_ref().is_some_and(|bounds| bounds.indexed == Some(false) || (bounds.indexed == Some(true) && behind(bounds))) {
        return Ok(recent.ended(Some(Unread::Unavailable)));
    }
    let mut more = snapshot.history.as_ref().is_some_and(|bounds| bounds.indexed == Some(true) && bounds.has_older);
    let mut cursor = snapshot.history.and_then(|bounds| bounds.before_cursor);
    let mut pages = 0;
    while more && !recent.full() {
        if pages == RECENT_HISTORY_PAGES {
            return Ok(recent.ended(Some(Unread::Limit)));
        }
        let mut query = IndexMap::from([("turns".to_owned(), THREAD_HISTORY_MAX_TURNS.to_string())]);
        if let Some(before) = cursor.take() {
            query.insert("before".to_owned(), before);
        }
        let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
        let res = api.request(DaemonMethod::Get, &agent_chat_routes::history(thread_id), opts).await.ok().filter(|res| res.status < 400);
        let Some(page) = res.map(|res| res.body) else { return Ok(recent.ended(Some(Unread::Unavailable))) };
        let Some(items) = json::get_array(&page, &["items"]) else { return Ok(recent.ended(Some(Unread::Unavailable))) };
        let empty = items.is_empty();
        let items: Vec<ThreadItem> = items.iter().filter_map(|item| json::from_ref(item).ok()).collect();
        recent.take(&items);
        cursor = json::get_str(&page, &["page", "beforeCursor"]).map(str::to_owned);
        more = cursor.is_some();
        // An empty page with no cursor is a block the host could not read back, never the thread's start.
        if !more && empty {
            return Ok(recent.ended(Some(Unread::Unavailable)));
        }
        pages += 1;
    }
    Ok(recent.ended(None))
}

/// The refusal of a `recent:N` past the images found: a count of the chat's images only when all of it was read.
fn no_such_recent(recent: &RecentImages) -> Error {
    let count = match recent.images.len() {
        0 => "no images".to_owned(),
        1 => "1 image".to_owned(),
        count => format!("{count} images"),
    };
    match recent.unread {
        Some(Unread::Unavailable) => {
            let message = format!("found {count} in this chat's latest messages, and its older history cannot be read right now. Try again shortly.");
            ToolError::new("INDEX_UNAVAILABLE", message).into()
        }
        Some(Unread::Limit) => {
            invalid(format!("found {count} in the part of this chat that was searched; older messages were not. Name an older image by attachment:<id>."))
        }
        None if recent.images.is_empty() => invalid("this chat has no images yet."),
        None => invalid(format!("this chat has only {count}.")),
    }
}

// The two entry points

/// Validate and read every input, in order; nothing partial. Fails with a `ToolError` whose message starts with
/// `<label>[i]: ` (TS's default label is `"images"`).
pub async fn resolve_chat_images(api: &dyn DaemonApi, caller: &ToolCaller, inputs: &[ChatImageInput], label: &str) -> Result<Vec<ResolvedChatImage>> {
    let thread = chat_thread(caller)?;
    let mut recent: Option<RecentImages> = None;
    let mut out = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        match resolve_input(api, thread, inputs, input, &mut recent).await {
            Ok(image) => out.push(image),
            Err(error) => {
                return Err(match error.downcast_ref::<ToolError>() {
                    Some(error) => {
                        let message = format!("{label}[{index}]: {}", error.message);
                        ToolError { code: error.code.clone(), message, detail: error.detail.clone() }.into()
                    }
                    None => error,
                });
            }
        }
    }
    Ok(out)
}

/// One input of the call. `recent` is the call's one walk of the thread's images.
async fn resolve_input(
    api: &dyn DaemonApi,
    thread: &ThreadCaller,
    inputs: &[ChatImageInput],
    input: &ChatImageInput,
    recent: &mut Option<RecentImages>,
) -> Result<ResolvedChatImage> {
    let path = input.path.as_deref().filter(|path| !str16::trim(path).is_empty());
    let r#ref = input.r#ref.as_deref().filter(|r#ref| !str16::trim(r#ref).is_empty());
    let r#ref = match (path, r#ref) {
        (Some(path), None) if thread.project_box_id.is_some() => return read_box_path(api, path).await,
        (Some(path), None) => return read_host_path(api, thread, path).await,
        (None, Some(r#ref)) => r#ref,
        _ => return Err(invalid("give exactly one of path or ref.")),
    };
    let n = match parse_chat_image_source(r#ref) {
        None => return Err(invalid("ref is \"recent:N\" (1 is the latest image in this chat) or \"attachment:<id>\".")),
        Some(ChatImageSource::Attachment { attachment_id }) => return read_attachment(api, &thread.thread_id, &attachment_id, None).await,
        Some(ChatImageSource::Recent { n }) => n as usize,
    };
    // One walk serves every recent:N of the call: the deepest asked.
    let depth = |entry: &ChatImageInput| match parse_chat_image_source(entry.r#ref.as_deref()?) {
        Some(ChatImageSource::Recent { n }) => Some(n as usize),
        _ => None,
    };
    let deepest = inputs.iter().filter_map(depth).max().unwrap_or(0);
    let recent = match recent {
        Some(recent) => recent,
        None => recent.insert(recent_images(api, &thread.thread_id, deepest).await?),
    };
    let Some(image) = recent.images.get(n - 1) else { return Err(no_such_recent(recent)) };
    read_attachment(api, &thread.thread_id, &image.attachment_id, image.name.as_deref()).await
}

/// Store an image as an attachment of the caller's thread (the chat upload path) and return its attachment id (TS:
/// `{attachmentId}`).
pub async fn store_chat_image(api: &dyn DaemonApi, caller: &ToolCaller, bytes: Bytes, mime_type: ChatImageMimeType, name: &str) -> Result<String> {
    let thread = chat_thread(caller)?;
    let failed = ("HOST_UNAVAILABLE", "The image could not be stored in this chat.");
    let meta = UploadAttachmentMeta { name: name.to_owned(), r#type: Some(mime_type.to_string()) };
    let res = match api.upload_attachment(&thread.thread_id, meta, Readable::from_chunks([bytes])).await {
        Ok(res) => res,
        Err(error) if error.is::<ToolError>() => return Err(error),
        Err(error) => {
            // The text can name a host path: logged, never returned.
            console::error(&format!("[mcp] chat image upload failed {error:?}"));
            return Err(ToolError::new(failed.0, failed.1).into());
        }
    };
    if res.status >= 400 {
        return Err(daemon_error(&DaemonResponse { status: res.status, body: res.value }, Some(failed)).into());
    }
    match res.value.get("id") {
        Some(Value::String(id)) => Ok(id.clone()),
        _ => Err(ToolError::new("INTERNAL", "the host did not return an attachment reference.").into()),
    }
}

#[cfg(test)]
#[path = "chat_images_test.rs"]
mod chat_images_test;
