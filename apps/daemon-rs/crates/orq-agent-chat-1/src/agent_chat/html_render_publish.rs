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
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderReference;
use rt::abort::AbortSignal;
use rt::fs::FileHandle;
use rt::stream::Bytes;
use rt::{ErrorClass, LocalBoxFuture};
use std::borrow::Cow;
use std::rc::Rc;

const MIB: i64 = 1024 * 1024;
/// One inlined image (spec §2.1).
const HTML_RENDER_MAX_IMAGE_BYTES: i64 = 10 * MIB;
/// The whole stored page, images inlined (spec §2.1).
const HTML_RENDER_MAX_PAGE_BYTES: i64 = 25 * MIB;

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

/// Open `real` (a realpath already checked to sit inside `root`) for reading, and prove the descriptor is still that file inside
/// `root`. Between the realpath and the open, a component of the path can be swapped for a symlink out of the project; so the last
/// component is opened with `O_NOFOLLOW`, and the descriptor's own path (`/proc/self/fd`, where there is one) must still resolve
/// inside `root`. Elsewhere, the path is resolved again and must name the very file the descriptor holds (same device and inode).
/// `None` when it does not: the image is then treated as outside the project.
pub async fn open_inside_root(real: &str, root: &str) -> Option<FileHandle> {
    todo!()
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

/// Replaces every local image reference whose real path is a regular image file inside `sandbox_root` with a data URI. Any other
/// path stays as written and is reported, missing or outside. Fails with a [`HtmlRenderPublishError`] on an image or page too large.
pub async fn inline_local_images(html: &str, sandbox_root: Option<&str>, images: Option<&dyn LocalImageReader>) -> rt::Result<InlineResult> {
    todo!()
}

/// The self-contained page that gets stored: the bootstrap first (so its head scan never runs over inlined image data), then local
/// images inlined. A page naming an image it cannot inline is refused, with every such path.
pub async fn prepare_html_render(html: &str, sandbox_root: Option<&str>, images: Option<&dyn LocalImageReader>) -> rt::Result<String> {
    todo!()
}

/// Prepare, measure (when asked), store, and answer the page's reference. Nothing is stored before the page is ready, so a refusal
/// leaves nothing behind; a page stored and then never referenced (the call's result lost) is collected by the host's attachment
/// sweep. Refusals are [`HtmlRenderPublishError`]s.
pub async fn publish_html_render(deps: &dyn HtmlRenderPublishDeps, input: PublishHtmlRenderInput) -> rt::Result<HtmlRenderReference> {
    todo!()
}
