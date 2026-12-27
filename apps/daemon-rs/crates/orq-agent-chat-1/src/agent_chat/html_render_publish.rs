//! Port of apps/daemon/src/agent-chat/html-render-publish.ts
//!
//! Publishing an agent's HTML page into its thread (spec 2026-10-14 §2.1, §2.2): what the `orquester` server's `html_render`
//! handler calls.
//!
//! Ported from T3 Code (MIT): `apps/server/src/htmlRender/HtmlRender.ts` (`prepare`, `publish`, local image inlining), adapted to
//! Orquester's boundaries: the page is stored through the agent host's attachment upload (the host owns the thread's attachment
//! namespace, its id, and its delete cascade), and a local image is inlined only from inside the thread's own project after
//! realpath.
//!
//! The stored page is self-contained: the theme + bridge bootstrap at the head, every local absolute image path replaced by a data
//! URI. The returned [`HtmlRenderReference`] is the only record of it: the tool's result carries it into the thread's log.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HTML_RENDER_MAX_HTML_CHARS, HTML_RENDER_MAX_TITLE_LENGTH, HtmlRenderReference, clamp_html_render_height, html_render_file_name,
    inject_html_render_bootstrap, is_html_render_attachment_id, read_html_render_reference,
};
use rt::abort::AbortSignal;
use rt::fs::{self, FileHandle, constants};
use rt::stream::Bytes;
use rt::{ErrorClass, LocalBoxFuture, path, str16};
use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

const MIB: i64 = 1024 * 1024;
/// One inlined image (spec §2.1).
const HTML_RENDER_MAX_IMAGE_BYTES: i64 = 10 * MIB;
/// The whole stored page, images inlined (spec §2.1).
const HTML_RENDER_MAX_PAGE_BYTES: i64 = 25 * MIB;

fn format_mib(bytes: i64) -> String {
    format!("{} MiB", rt::num::to_fixed(bytes as f64 / MIB as f64, 1))
}

rt::string_enum! {
    pub enum HtmlRenderPublishErrorCode {
        InvalidInput = "invalid-input",
        ImagesNotFound = "images-not-found",
        ImagesOutsideProject = "images-outside-project",
        ImageTooLarge = "image-too-large",
        PageTooLarge = "page-too-large",
        StoreFailed = "store-failed",
        Cancelled = "cancelled",
    }
}

/// A refusal the tool handler answers as an MCP error result, message verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlRenderPublishError {
    pub code: HtmlRenderPublishErrorCode,
    pub message: String,
}
impl HtmlRenderPublishError {
    pub fn new(code: HtmlRenderPublishErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for HtmlRenderPublishError {
    fn name(&self) -> Cow<'static, str> {
        "HtmlRenderPublishError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// `(width, content height)` pairs: `HtmlRenderReference::heights` when present.
pub type HtmlRenderHeights = Vec<(i64, i64)>;

/// What [`publish_html_render`] needs of the daemon.
#[async_trait(?Send)]
pub trait HtmlRenderPublishDeps {
    /// Store `bytes` as an attachment of `thread_id` named `file_name` (an `.html` name, so the host mints a `-html` id), answering
    /// the id. The daemon's is the agent-chat service's upload to the host.
    async fn store_attachment(&self, thread_id: &str, file_name: &str, bytes: Bytes) -> rt::Result<String>;
    /// The realpath of the directory local images must sit inside (the thread's project, already confined to the workspaces root),
    /// or `None` when the thread has none (then no local image is inlined).
    async fn sandbox_root(&self, thread_id: &str) -> rt::Result<Option<String>>;
    /// boxes: the reader of a project whose files live in a box (`boxes/remote/fs/images.rs`), `None` for a host project (then
    /// this host's disk is read, as always). Default: every project is a host project.
    fn images(&self, _sandbox_root: &str) -> rt::Result<Option<Rc<dyn LocalImageReader>>> {
        Ok(None)
    }
}

/// [`LocalImageReader::stat`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalImageStat {
    pub is_file: bool,
    pub size: i64,
}

/// boxes: local images read from somewhere other than this host's disk (a box project's files, spec §8.9). Paths in and out are
/// host paths; every answer carries the same guarantees as the host code below. An `Err` fails the whole publish.
#[async_trait(?Send)]
pub trait LocalImageReader {
    /// The realpath of `path` (an image reference as written), or `None` when it does not resolve.
    async fn realpath(&self, path: &str) -> rt::Result<Option<String>>;
    /// What is at a realpath (following links), or `None` when nothing is.
    async fn stat(&self, real: &str) -> rt::Result<Option<LocalImageStat>>;
    /// At most `limit + 1` bytes of `real` (a realpath already checked to sit inside `root`), or `None` when it is no longer that
    /// regular file inside `root`.
    async fn read_inside(&self, real: &str, root: &str, limit: i64) -> rt::Result<Option<Bytes>>;
}

/// `PublishHtmlRenderInput["measure"]`: the prepared page to its heights, or `None` (no browser).
pub type HtmlRenderMeasure = Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<Option<HtmlRenderHeights>>>>;

/// What to publish.
#[derive(Clone, Default)]
pub struct PublishHtmlRenderInput {
    pub thread_id: String,
    pub html: String,
    pub title: String,
    /// The agent's frame height; clamped to 80..2000. Not finite: `InvalidInput`.
    pub height: f64,
    /// `(width, content height)` pairs already measured (the preview service).
    pub heights: Option<HtmlRenderHeights>,
    /// Measures the PREPARED page (bootstrap in, images inlined) at the client widths. Used only when `heights` is absent; an error
    /// publishes without heights.
    pub measure: Option<HtmlRenderMeasure>,
    /// The call's own: once aborted, nothing is stored (no page nobody will reference).
    pub signal: Option<AbortSignal>,
}

// Local image inlining

fn image_mime_type(extension: &str) -> &'static str {
    match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

struct ImageReference<'a> {
    range: Range<usize>,
    path: &'a str,
}

/// An absolute image path (POSIX `/…`, not protocol-relative `//…`, or Windows `C:\…` / `C:/…`) that is a whole quoted string
/// (`"…"`, `'…'`, `` `…` ``) or an unquoted CSS `url(…)`. URLs, `data:`, `blob:` and relative paths never match.
fn find_local_images(html: &str) -> Vec<ImageReference<'_>> {
    let pattern = rt::re!(
        concat!(
            r#"(["'\x60])((?:/(?!/)|[a-z]:[\\/])(?:(?!\1)[^\r\n]){0,2048}?\.(?:png|jpg|jpeg|gif|webp|avif|svg|bmp|ico))\1"#,
            r#"|url\(\s*((?:/(?!/)|[a-z]:[\\/])[^\s"'\x60()]{0,2048}?\.(?:png|jpg|jpeg|gif|webp|avif|svg|bmp|ico))\s*\)"#
        ),
        "gi"
    );
    pattern
        .match_all(html)
        .filter_map(|found| {
            let range = found.group_range(2).or_else(|| found.group_range(3))?;
            let path = html.get(range.clone())?;
            Some(ImageReference { range, path })
        })
        .collect()
}

/// Inside a JS string literal a Windows path's backslashes are escaped.
fn file_path_for(reference: &str) -> Cow<'_, str> {
    if rt::re!(r"^[a-z]:", "i").test(reference) { reference.replace("\\\\", "\\").into() } else { reference.into() }
}

fn data_uri_prefix(file: &str) -> String {
    let extension = file.rsplit('.').next().unwrap_or_default().to_lowercase();
    format!("data:{};base64,", image_mime_type(&extension))
}

/// The text just past the next `token`, or `None` when it never appears.
fn after<'a>(text: &'a str, token: &str) -> Option<&'a str> {
    text.split_once(token).map(|(_, rest)| rest)
}

/// The text just past a doctype whose body `text` starts with, honouring quotes and its internal subset.
fn after_doctype(mut text: &str) -> Option<&str> {
    let mut in_subset = false;
    while let Some(char) = text.chars().next() {
        let next = &text[char.len_utf8()..];
        text = match char {
            '"' => after(next, "\"")?,
            '\'' => after(next, "'")?,
            _ if in_subset && text.starts_with("<!--") => after(&text[4..], "-->")?,
            _ if in_subset && text.starts_with("<?") => after(&text[2..], "?>")?,
            '>' if !in_subset => return Some(next),
            _ => {
                match char {
                    '[' => in_subset = true,
                    ']' => in_subset = false,
                    _ => {}
                }
                next
            }
        };
    }
    None
}

/// Whether an XML document's root element is `<svg>`, after any processing instructions, comments, and a doctype. One forward
/// pass, so no input can make it slow, and quoted text never counts as markup.
fn has_svg_root(text: &str) -> bool {
    let mut rest = Some(text);
    while let Some(text) = rest {
        let text = str16::trim_start(text);
        rest = if let Some(body) = text.strip_prefix("<?") {
            after(body, "?>")
        } else if let Some(body) = text.strip_prefix("<!--") {
            after(body, "-->")
        } else if let Some(body) = text.get(..9).filter(|start| start.eq_ignore_ascii_case("<!doctype")).map(|_| &text[9..]) {
            after_doctype(body)
        } else {
            // XML names are case-sensitive, and only these characters can end one here.
            return text.strip_prefix("<svg").is_some_and(|after| after.starts_with([' ', '\t', '\r', '\n', '/', '>']));
        };
    }
    false
}

/// Whether file bytes are an image, whatever the file is named, so a symlink or a renamed file cannot carry other data (a secret)
/// into a page.
fn is_image_bytes(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(12)];
    if head.starts_with(b"\x89PNG")
        || head.starts_with(b"\xff\xd8\xff")
        || head.starts_with(b"GIF8")
        || head.starts_with(b"\0\0\x01\0")
        || (head.starts_with(b"BM") && head.get(6..10) == Some(b"\0\0\0\0".as_slice()))
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()))
        || head.get(4..12).is_some_and(|brand| [b"ftypavif", b"ftypavis", b"ftypmif1"].iter().any(|known| brand == known.as_slice()))
    {
        return true;
    }
    rt::buffer::TextDecoder::new().decode(&bytes[..bytes.len().min(4096)]).is_ok_and(|text| has_svg_root(&text))
}

/// Whether `child` is `root` or inside it (both already realpaths).
fn is_inside(root: &str, child: &str) -> bool {
    let relative = path::relative(root, child);
    relative.is_empty() || (!relative.starts_with("..") && !path::is_absolute(&relative))
}

/// Open `real` (a realpath already checked to sit inside `root`) for reading, and prove the descriptor is still that file inside
/// `root`. Between the realpath and the open, a component of the path can be swapped for a symlink out of the project; so the last
/// component is opened with `O_NOFOLLOW`, and the descriptor's own path (`/proc/self/fd`, where there is one) must still resolve
/// inside `root`. Elsewhere, the path is resolved again and must name the very file the descriptor holds (same device and inode).
/// `None` when it does not: the image is then treated as outside the project.
pub async fn open_inside_root(real: &str, root: &str) -> Option<FileHandle> {
    // O_NONBLOCK: a FIFO swapped in for the image must not block a pool thread on open waiting for a writer (S-M2); a regular file
    // reads the same either way, and anything that is not one is refused by the stat below.
    let handle = fs::open(real, constants::O_RDONLY | constants::O_NOFOLLOW | constants::O_NONBLOCK).await.ok()?;
    if holds_file_inside(&handle, real, root).await.unwrap_or(false) {
        return Some(handle);
    }
    let _ = handle.close().await;
    None
}

async fn holds_file_inside(handle: &FileHandle, real: &str, root: &str) -> rt::Result<bool> {
    let info = handle.stat().await?;
    if !info.is_file() {
        return Ok(false);
    }
    if let Ok(fd_path) = fs::readlink(&format!("/proc/self/fd/{}", handle.fd())).await {
        return Ok(is_inside(root, &fd_path));
    }
    let again = fs::realpath(real).await?;
    let now = fs::stat(&again).await?;
    Ok(is_inside(root, &again) && now.dev == info.dev && now.ino == info.ino)
}

/// At most `limit + 1` bytes from an open file: one past the limit tells "too large" from "exactly".
async fn read_bounded(handle: &FileHandle, limit: i64) -> rt::Result<Bytes> {
    async fn read(handle: &FileHandle, length: usize) -> rt::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while bytes.len() < length {
            let more = handle.read_up_to(length - bytes.len(), Some(bytes.len() as i64)).await?;
            if more.is_empty() {
                break;
            }
            if bytes.is_empty() {
                bytes = more;
            } else {
                bytes.extend_from_slice(&more);
            }
        }
        Ok(bytes)
    }
    let bytes = read(handle, limit as usize + 1).await;
    handle.close().await?;
    bytes.map(Bytes::from)
}

/// [`inline_local_images`]'s answer (TS's private `InlineResult`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlineResult {
    pub html: String,
    /// Paths that do not name a readable image file.
    pub missing: Vec<String>,
    /// Paths that resolve outside the sandbox root (or there is none).
    pub outside: Vec<String>,
}

/// The size of `bytes` bytes in base64.
fn base64_length(bytes: i64) -> i64 {
    (bytes + 2) / 3 * 4
}

/// Replaces every local image reference whose real path is a regular image file inside `sandbox_root` with a data URI. Any other
/// path stays as written and is reported, missing or outside. Fails with a [`HtmlRenderPublishError`] on an image or page too large.
pub async fn inline_local_images(html: &str, sandbox_root: Option<&str>, images: Option<&dyn LocalImageReader>) -> rt::Result<InlineResult> {
    struct File<'a> {
        path: &'a str,
        real: String,
        size: i64,
    }
    let references = find_local_images(html);
    let unique: IndexSet<&str> = references.iter().map(|reference| reference.path).collect();
    let mut missing = Vec::new();
    let mut outside = Vec::new();
    let mut files: Vec<File<'_>> = Vec::new();
    for reference in unique {
        let file_path = file_path_for(reference);
        let real = match images {
            Some(images) => images.realpath(&file_path).await?,
            None => fs::realpath(&file_path).await.ok(),
        };
        let info = match (&real, images) {
            (None, _) => None,
            (Some(real), Some(images)) => images.stat(real).await?,
            (Some(real), None) => fs::stat(real).await.ok().map(|found| LocalImageStat { is_file: found.is_file(), size: found.size }),
        };
        let (Some(real), Some(info)) = (real, info.filter(|info| info.is_file)) else {
            missing.push(reference.to_owned());
            continue;
        };
        if !sandbox_root.is_some_and(|root| is_inside(root, &real)) {
            outside.push(reference.to_owned());
            continue;
        }
        if info.size > HTML_RENDER_MAX_IMAGE_BYTES {
            return Err(HtmlRenderPublishError::new(
                HtmlRenderPublishErrorCode::ImageTooLarge,
                format!(
                    "{reference} is {}; each local image must be at most {}.",
                    format_mib(info.size),
                    format_mib(HTML_RENDER_MAX_IMAGE_BYTES)
                ),
            )
            .into());
        }
        files.push(File { path: reference, real, size: info.size });
    }
    let sizes: IndexMap<&str, i64> = files.iter().map(|file| (file.path, file.size)).collect();
    let page_bytes = references.iter().fold(html.len() as i64, |total, reference| match sizes.get(reference.path) {
        None => total,
        Some(size) => total + data_uri_prefix(reference.path).len() as i64 + base64_length(*size) - reference.path.len() as i64,
    });
    if page_bytes > HTML_RENDER_MAX_PAGE_BYTES {
        return Err(page_too_large(page_bytes).into());
    }
    // Files can grow after `stat`: each read stops one byte past the image limit, and reading stops once the images read so far
    // cannot fit the page.
    let mut data_uris: IndexMap<&str, String> = IndexMap::new();
    let mut read_bytes = 0;
    for file in &files {
        let bytes = match (images, sandbox_root) {
            (Some(images), Some(root)) => {
                let Some(bytes) = images.read_inside(&file.real, root, HTML_RENDER_MAX_IMAGE_BYTES).await? else {
                    outside.push(file.path.to_owned());
                    continue;
                };
                Some(bytes)
            }
            _ => {
                let handle = match sandbox_root {
                    None => None,
                    Some(root) => open_inside_root(&file.real, root).await,
                };
                let Some(handle) = handle else {
                    outside.push(file.path.to_owned());
                    continue;
                };
                read_bounded(&handle, HTML_RENDER_MAX_IMAGE_BYTES).await.ok()
            }
        };
        let Some(bytes) = bytes.filter(|bytes| is_image_bytes(bytes)) else {
            missing.push(file.path.to_owned());
            continue;
        };
        if bytes.len() as i64 > HTML_RENDER_MAX_IMAGE_BYTES {
            return Err(HtmlRenderPublishError::new(
                HtmlRenderPublishErrorCode::ImageTooLarge,
                format!("{} is over {}; each local image must be at most that.", file.path, format_mib(HTML_RENDER_MAX_IMAGE_BYTES)),
            )
            .into());
        }
        read_bytes += base64_length(bytes.len() as i64);
        if read_bytes > HTML_RENDER_MAX_PAGE_BYTES {
            return Err(page_too_large(read_bytes).into());
        }
        data_uris.insert(file.path, data_uri_prefix(file.path) + &rt::base64::encode(&bytes));
    }
    let mut inlined = String::new();
    let mut cursor = 0;
    for reference in &references {
        let Some(data_uri) = data_uris.get(reference.path) else { continue };
        inlined.push_str(&html[cursor..reference.range.start]);
        inlined.push_str(data_uri);
        cursor = reference.range.end;
    }
    inlined.push_str(&html[cursor..]);
    let inlined_bytes = inlined.len() as i64;
    if inlined_bytes > HTML_RENDER_MAX_PAGE_BYTES {
        return Err(page_too_large(inlined_bytes).into());
    }
    Ok(InlineResult { html: inlined, missing, outside })
}

fn page_too_large(bytes: i64) -> HtmlRenderPublishError {
    HtmlRenderPublishError::new(
        HtmlRenderPublishErrorCode::PageTooLarge,
        format!("With its images inlined the page is {}; the limit is {}. Use smaller images.", format_mib(bytes), format_mib(HTML_RENDER_MAX_PAGE_BYTES)),
    )
}

// Prepare + publish

/// The self-contained page that gets stored: the bootstrap first (so its head scan never runs over inlined image data), then local
/// images inlined. A page naming an image it cannot inline is refused, with every such path.
pub async fn prepare_html_render(html: &str, sandbox_root: Option<&str>, images: Option<&dyn LocalImageReader>) -> rt::Result<String> {
    let invalid = |message: String| HtmlRenderPublishError::new(HtmlRenderPublishErrorCode::InvalidInput, message);
    if str16::trim(html).is_empty() {
        return Err(invalid("The page is empty.".into()).into());
    }
    let length = str16::len(html);
    if length > HTML_RENDER_MAX_HTML_CHARS {
        return Err(invalid(format!("The page is {length} characters; the limit is {HTML_RENDER_MAX_HTML_CHARS}.")).into());
    }
    let inlined = inline_local_images(&inject_html_render_bootstrap(html), sandbox_root, images).await?;
    if !inlined.outside.is_empty() {
        return Err(HtmlRenderPublishError::new(
            HtmlRenderPublishErrorCode::ImagesOutsideProject,
            format!(
                "These local images are outside this thread's project, so they cannot be shown: {}. Copy them into the project, or remove them.",
                inlined.outside.join(", ")
            ),
        )
        .into());
    }
    if !inlined.missing.is_empty() {
        return Err(HtmlRenderPublishError::new(
            HtmlRenderPublishErrorCode::ImagesNotFound,
            format!(
                "These local images could not be read: {}. Use absolute paths to existing image files, or remove them.",
                inlined.missing.join(", ")
            ),
        )
        .into());
    }
    Ok(inlined.html)
}

/// Prepare, measure (when asked), store, and answer the page's reference. Nothing is stored before the page is ready, so a refusal
/// leaves nothing behind; a page stored and then never referenced (the call's result lost) is collected by the host's attachment
/// sweep. Refusals are [`HtmlRenderPublishError`]s.
pub async fn publish_html_render(deps: &dyn HtmlRenderPublishDeps, input: PublishHtmlRenderInput) -> rt::Result<HtmlRenderReference> {
    if !input.height.is_finite() {
        return Err(HtmlRenderPublishError::new(HtmlRenderPublishErrorCode::InvalidInput, "A page needs a title and a height.").into());
    }
    let title = str16::slice(str16::trim(&input.title), 0, HTML_RENDER_MAX_TITLE_LENGTH as i64);
    let title = if title.is_empty() { "HTML" } else { &*title };
    let root = deps.sandbox_root(&input.thread_id).await?;
    let images = match &root {
        None => None,
        Some(root) => deps.images(root)?,
    };
    // Compared against each image's realpath, so it must be one too (taken where the images are).
    let sandbox_root = match (&root, &images) {
        (None, _) => None,
        (Some(root), Some(images)) => images.realpath(root).await?,
        (Some(root), None) => fs::realpath(root).await.ok(),
    };
    let html = prepare_html_render(&input.html, sandbox_root.as_deref(), images.as_deref()).await?;
    let mut heights = input.heights;
    if let (None, Some(measure)) = (&heights, &input.measure) {
        heights = measure(html.clone()).await.ok().flatten();
    }
    if input.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(HtmlRenderPublishError::new(HtmlRenderPublishErrorCode::Cancelled, "The call was cancelled.").into());
    }
    let not_saved = || HtmlRenderPublishError::new(HtmlRenderPublishErrorCode::StoreFailed, "The page could not be saved.");
    let attachment_id = deps.store_attachment(&input.thread_id, &html_render_file_name(title), Bytes::from(html)).await.map_err(|error| {
        if error.message().is_empty() {
            return not_saved();
        }
        HtmlRenderPublishError::new(HtmlRenderPublishErrorCode::StoreFailed, format!("The page could not be saved: {}", error.message()))
    })?;
    if !is_html_render_attachment_id(&attachment_id) {
        return Err(not_saved().into());
    }
    // Through the shared reader, so the reference is exactly what every client will read back: clamped, sorted, and heights dropped
    // whole if any is bad.
    let reference = HtmlRenderReference { attachment_id, title: title.to_owned(), height: clamp_html_render_height(input.height), heights };
    read_html_render_reference(&rt::json::to_value(&reference)).ok_or_else(|| not_saved().into())
}

#[cfg(test)]
#[path = "html_render_publish_test.rs"]
mod html_render_publish_test;
