//! Port of apps/daemon/src/boxes/remote/fs/routes.ts
//!
//! The `/api/fs/*` routes for paths inside a box project.
//!
//! [`register_box_fs_routing`] installs ONE `preHandler` hook on the daemon's app. For each file route it finds the request's target
//! path, asks the `BoxRegistry` where it lives, and:
//!
//! - host (no registry, the plugin off, a host project): does nothing; the route's own handler runs, unchanged;
//! - a box project: answers the request here, through the box link, with the same request validation, status codes, error codes and
//!   response shapes as the host handler, and the host handler never runs;
//! - a box that is not usable: 409 `BOX_NOT_READY` / 410 `BOX_DESTROYED`.
//!
//! Containment: the box project's folder is the sandbox root. Each target is realpath'd IN THE BOX (its deepest existing ancestor)
//! and must stay inside the project's folder (also realpath'd in the box); the folder itself must be inside the daemon's `fsRoot`
//! (checked on the host, where its stub is). Every path in and out is a host path; Windows boxes map both ways (`paths.rs`), error
//! messages included.
use crate::boxes::remote::fs::archive::{list_box_archive_entries, spawn_box_dir_zip, zip_tool_of};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    BoxFsKind, BoxOs, BoxPathMap, FsCapabilitiesResponse, FsEntry, FsEntryKind, FsListResponse, FsReadResponse, FsUploadConflictKind, FsUploadResponse,
    MAX_UPLOAD_BYTES,
};
use orq_boxes_1::boxes::contracts::{BoxProcessExt, BoxRegistry};
use orq_boxes_remote_1::boxes::remote::fs::errors::{BoxFsUnavailableError, errno_of, fs_error};
use orq_boxes_remote_1::boxes::remote::fs::exec::box_tools;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsLocation, ProjectFsMkdirOptions, ProjectFsReadOptions, ProjectFsRenameOptions,
    ProjectFsRmOptions, ProjectFsStat, ProjectFsStatOptions, ProjectFsWriteOptions, locate_project_fs,
};
use orq_boxes_remote_1::boxes::remote::fs::search::{list_box_project_files, search_box_project_files};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_root_2::download::{content_disposition, send_file_download};
use orq_root_2::search::{FsSearchError, ListProjectFilesOptions, SearchProjectFilesOptions};
use orq_root_5::fs_path_query::fs_path_from_query;
use orq_root_5::parquet::{ParquetRequestError, ParquetSource, ParquetWindowOptions, read_parquet_window};
use orq_root_5::upload_stream::{
    MAX_UPLOAD_RENAME_ATTEMPTS, UploadTooLargeError, capped_upload_body, declared_length_exceeds_cap, is_upload_too_large, next_available_name,
    refuse_upload, upload_temp_path,
};
use parquet_js::{AsyncBuffer, cached_async_buffer};
use rt::abort::{AbortController, AbortSignal};
use rt::http::HeaderValue;
use rt::events::Subscription;
use rt::path::posix;
use rt::stream::Bytes;
use rt::json::{self, Value};
use rt::{Error, LocalBoxFuture, Regex, Result, buffer, num, regex, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// What the file routes of box projects use.
#[derive(Clone)]
pub struct BoxFsRoutingDeps {
    /// The registry, read per request (absent while the plugin is off: everything is host).
    pub boxes: Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>,
    /// The daemon's file sandbox root, read per request (it follows `PUT /api/config/daemon`).
    pub fs_root: Rc<dyn Fn() -> String>,
    /// `/api/fs/raw`'s in-memory cap (the host route's own).
    pub raw_max_bytes: i64,
    /// `(safe, raw)`: close the sessions, browser tabs and desktops rooted at a deleted tree, as `DELETE /api/fs` does on the host.
    /// `safe` is the checked path, `raw` the request's own (resolved) spelling.
    pub close_under: Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<()>>>,
}

/// A request on its way to a box.
struct RouteContext {
    request: Request,
    reply: Reply,
    fs: BoxProjectFs,
    project_root: String,
    deps: BoxFsRoutingDeps,
}
impl RouteContext {
    /// Contain a target path (see the module doc); answers its host form.
    async fn contain(&self, target: &str) -> Result<String> {
        // The project's folder inside the daemon's sandbox (its host stub), then the target inside the folder, in the box.
        assert_inside_fs_root(&(self.deps.fs_root)(), &self.project_root).await?;
        self.fs.assert_inside(&self.project_root, target).await
    }
    /// [`Self::contain`] of the request's `path`/`p`.
    async fn contain_query(&self) -> Result<String> {
        self.contain(&query_path(&self.request).unwrap_or_default()).await
    }
    fn flag(&self, name: &str) -> bool {
        self.request.query().get(name) == Some("1")
    }
    fn body_str(&self, name: &str) -> String {
        body_str(&self.request, name).unwrap_or_default()
    }
    async fn stat(&self, path: &str) -> Result<Option<ProjectFsStat>> {
        self.fs.stat(path, ProjectFsStatOptions::default()).await
    }
    async fn lstat(&self, path: &str) -> Result<Option<ProjectFsStat>> {
        self.fs.stat(path, ProjectFsStatOptions::LSTAT).await
    }
    async fn mkdir_all(&self, path: &str) -> Result<()> {
        self.fs.mkdir(path, ProjectFsMkdirOptions { recursive: true }).await
    }
    async fn discard(&self, tmp: &str) {
        let _ = self.fs.rm(tmp, ProjectFsRmOptions { force: true, recursive: false }).await;
    }
    fn ok(&self) -> Result<Payload> {
        self.reply.send(json!({ "ok": true }))
    }
    fn refuse(&self, status: i64, code: &str, message: &str) -> Result<Payload> {
        self.reply.code(status).send(json!({ "code": code, "message": message }))
    }
    /// The answer to a failed request.
    fn send_error(&self, error: &Error) -> Result<Payload> {
        if let Some(error) = error.downcast_ref::<BoxFsUnavailableError>() {
            return self.refuse(error.status(), error.code.as_str(), &error.message);
        }
        if error.is::<FsSandboxError>() {
            return self.refuse(403, "FS_FORBIDDEN", error.message());
        }
        if let Some(error) = error.downcast_ref::<FsSearchError>() {
            let mut answer = json!({ "code": error.code, "message": error.message });
            if let Some(field) = error.field {
                answer["field"] = field.as_str().into();
            }
            return self.reply.code(error.status).send(answer);
        }
        self.refuse(400, "FS_ERROR", &host_message(&self.fs, error.message()))
    }
    /// `await run`, its failure answered.
    fn answer(&self, answered: Result<Payload>) -> Result<Payload> {
        answered.or_else(|error| self.send_error(&error))
    }
}

/// The routes that serve a box project.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoxRoute {
    /// File browser: list a directory.
    List,
    /// File browser: recursive file listing for quick-open (run in the box).
    Files,
    /// File browser: content search across a project subtree (ripgrep in the box).
    Search,
    /// Read a file's text content (capped at 1 MB).
    Read,
    /// Read a file's RAW bytes for the preview viewers (capped like the host route).
    Raw,
    /// List an archive's contents (7z/bsdtar in the box).
    Archive,
    /// A parquet file's schema + a window of rows: ranged reads over the link, never the whole file.
    Parquet,
    /// Capabilities of the box that holds `?path=` (the host route answers for the host without one).
    Capabilities,
    /// Download a file (streamed out of the box) or a folder (zipped in the box, streamed).
    Download,
    /// Write (save) a file's text content.
    Write,
    /// Create a file or directory.
    Create,
    /// Rename in place (same parent); a name conflict is 409 FS_EXISTS. See the host route for the parent-only realpath.
    Rename,
    /// Upload one file: the body streams straight into the box (temp file beside the target, then renamed). A refusal closes the
    /// connection: the body may be unread.
    Upload,
    /// Delete a file or folder (and close what runs under it). The box project's own folder goes only with the project.
    Delete,
}
impl BoxRoute {
    fn of(method: &str, url: &str) -> Option<Self> {
        Some(match (method, url) {
            ("GET", "/api/fs") => Self::List,
            ("GET", "/api/fs/files") => Self::Files,
            ("GET", "/api/fs/search") => Self::Search,
            ("GET", "/api/fs/read") => Self::Read,
            ("GET", "/api/fs/raw") => Self::Raw,
            ("GET", "/api/fs/archive") => Self::Archive,
            ("GET", "/api/fs/parquet") => Self::Parquet,
            ("GET", "/api/fs/capabilities") => Self::Capabilities,
            ("GET", "/api/fs/download") => Self::Download,
            ("PUT", "/api/fs/write") => Self::Write,
            ("POST", "/api/fs/create") => Self::Create,
            ("POST", "/api/fs/rename") => Self::Rename,
            ("POST", "/api/fs/upload") => Self::Upload,
            ("DELETE", "/api/fs") => Self::Delete,
            _ => return None,
        })
    }

    /// The path that decides where the request goes; `None` = let the host handler answer (its 400).
    fn target(self, request: &Request) -> Result<Option<Value>> {
        let query = request.query();
        let given = |name: &str| query.to_value().get(name).filter(|value| json::truthy(value)).cloned();
        let body_path = || request.body_value()?.get("path").filter(|path| json::truthy(path)).cloned();
        Ok(match self {
            Self::Search => given("q").and_then(|_| target_path(request)),
            Self::Write => body_path().filter(|_| body_str(request, "content").is_some()),
            Self::Create => body_path().filter(|_| matches!(body_str(request, "kind").as_deref(), Some("file" | "dir"))),
            Self::Rename => body_path().filter(|_| body_str(request, "newName").is_some_and(|name| !str16::trim(&name).is_empty())),
            // Routed on where the file lands, not on `destDir` alone: `destDir=<workspace>` with `relativePath=<box project>/a.txt`
            // writes into the box project, never its host stub.
            Self::Upload => {
                let (Some(dest_dir), Some(relative_path)) = (given("destDir"), given("relativePath")) else { return Ok(None) };
                let segments = path_segments(relative_path.as_str().ok_or_else(|| Error::type_error("relativePath.split is not a function"))?);
                // An invalid relativePath is refused by whichever handler answers (both refuse `..`).
                if segments.iter().any(|segment| is_dots(segment)) {
                    return Ok(Some(dest_dir));
                }
                let dest_dir = dest_dir.as_str().ok_or_else(|| json::not_a_string("path", Some(&dest_dir)))?;
                Some(posix::join(&[&[dest_dir], segments.as_slice()].concat()).into())
            }
            Self::Delete => given("path"),
            _ => target_path(request),
        })
    }

    async fn serve(self, cx: &RouteContext) -> Result<Payload> {
        match self {
            Self::List => cx.answer(list(cx).await),
            Self::Files => until_closed(cx, |signal| files(cx, signal)).await,
            Self::Search => until_closed(cx, |signal| search(cx, signal)).await,
            Self::Read => cx.answer(read(cx).await),
            Self::Raw => cx.answer(raw(cx).await),
            Self::Archive => cx.answer(archive(cx).await),
            Self::Parquet => match parquet(cx).await {
                Err(error) if error.is::<ParquetRequestError>() => cx.refuse(400, "FS_ERROR", error.message()),
                answered => cx.answer(answered),
            },
            Self::Capabilities => cx.answer(capabilities(cx).await),
            Self::Download => download(cx).await,
            Self::Write => cx.answer(write(cx).await),
            Self::Create => cx.answer(create(cx).await),
            Self::Rename => rename(cx).await,
            Self::Upload => upload(cx).await,
            Self::Delete => cx.answer(delete(cx).await),
        }
    }
}

/// [`query_path`]; a `path` given several times is a list, which no path is made of.
fn target_path(request: &Request) -> Option<Value> {
    let query = request.query();
    match query.value("path") {
        Some(HeaderValue::Many(paths)) if !query.has("p") => Some(paths.clone().into()),
        _ => fs_path_from_query(&query).map(Value::from),
    }
}
fn query_path(request: &Request) -> Option<String> {
    fs_path_from_query(&request.query())
}

/// `body[name]` when it is a string.
fn body_str(request: &Request, name: &str) -> Option<String> {
    request.body_value()?.get(name)?.as_str().map(str::to_owned)
}

fn path_segments(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|segment| !segment.is_empty()).collect()
}
fn is_dots(name: &str) -> bool {
    name == "." || name == ".."
}

/// A box error message with box paths spelled as host paths (Windows boxes).
fn host_message(fs: &BoxProjectFs, message: &str) -> String {
    let BoxPathMap::WindowsPrefix { prefix } = fs.connection.paths() else { return message.to_owned() };
    let prefix = regex::escape(prefix.trim_end_matches(['\\', '/']));
    // A path may hold spaces, commas and apostrophes: it runs to a character no Windows path has, or to the next path.
    let Ok(box_paths) = Regex::new(&format!(r#"{prefix}(?:[\\/](?:(?!{prefix})[^:"<>|?*\r\n])*)?"#), "gi") else { return message.to_owned() };
    box_paths.replace_with(message, |found| {
        let box_path = found.str(0);
        fs.paths.to_host(box_path).unwrap_or_else(|| box_path.to_owned())
    })
}

/// A request whose client went away: nobody reads an answer; drop the socket.
fn abandon(reply: &Reply) {
    reply.hijack();
    reply.raw().destroy();
}

/// A signal tied to the client closing the response (as the host search routes do).
fn abort_on_close(reply: &Reply) -> (AbortSignal, Subscription) {
    let abort = AbortController::new();
    let signal = abort.signal();
    (signal, reply.raw().on_close(move || abort.abort()))
}

/// Serves a listing or search that stops once its client is gone.
async fn until_closed<F: Future<Output = Result<Payload>>>(cx: &RouteContext, run: impl FnOnce(AbortSignal) -> F) -> Result<Payload> {
    let (signal, closing) = abort_on_close(&cx.reply);
    let answered = match run(signal.clone()).await {
        Err(_) if signal.aborted() => {
            abandon(&cx.reply);
            Ok(Payload::Reply)
        }
        answered => cx.answer(answered),
    };
    closing.off();
    answered
}

async fn list(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    let listed = cx.fs.readdir(&safe).await?;
    let entries = listed.into_iter().map(|entry| {
        let (full, fs) = (posix::join(&[&safe, &entry.name]), cx.fs.clone());
        async move {
            let kind = if entry.kind == BoxFsKind::Dir { FsEntryKind::Dir } else { FsEntryKind::File };
            let size = match entry.kind {
                BoxFsKind::File => entry.size,
                BoxFsKind::Dir => 0,
                // The host stats (follows) each non-directory: a symlink shows its target's size.
                BoxFsKind::Symlink | BoxFsKind::Other => {
                    let stat = fs.stat(&full, ProjectFsStatOptions::default()).await;
                    stat.ok().flatten().map_or(0, |stat| stat.size)
                }
            };
            FsEntry { name: entry.name, path: full, kind, size }
        }
    });
    let mut entries = rt::promise::all_settled(entries).await;
    rt::sort::sort_by(&mut entries, |a, b| (a.kind != FsEntryKind::Dir).cmp(&(b.kind != FsEntryKind::Dir)).then_with(|| rt::intl::locale_compare(&a.name, &b.name)));
    let parent = Some(posix::dirname(&safe)).filter(|parent| *parent != safe);
    cx.reply.send_json(&FsListResponse { path: safe, parent, entries })
}

async fn files(cx: &RouteContext, signal: AbortSignal) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    let options = ListProjectFilesOptions { include_ignored: cx.flag("includeIgnored"), signal: Some(signal), ..Default::default() };
    cx.reply.send_json(&list_box_project_files(&cx.fs, &safe, options).await?)
}

async fn search(cx: &RouteContext, signal: AbortSignal) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    let given = |name: &str| cx.request.query_str(name);
    // `engine` is never read from the query, as on the host.
    let options = SearchProjectFilesOptions {
        query: given("q").unwrap_or_default(),
        case_sensitive: cx.flag("caseSensitive"),
        whole_word: cx.flag("wholeWord"),
        regex: cx.flag("regex"),
        include: given("include"),
        exclude: given("exclude"),
        max_results: given("maxResults").map(Into::into),
        include_ignored: cx.flag("includeIgnored"),
        signal: Some(signal),
    };
    cx.reply.send_json(&search_box_project_files(&cx.fs, &safe, options).await?)
}

async fn read(cx: &RouteContext) -> Result<Payload> {
    const CAP: i64 = 1024 * 1024;
    let safe = cx.contain_query().await?;
    let Some(info) = cx.stat(&safe).await? else {
        return Err(fs_error("ENOENT", &format!("no such file or directory, open '{safe}'")));
    };
    if info.kind == BoxFsKind::Dir {
        return Err(fs_error("EISDIR", "illegal operation on a directory, read"));
    }
    let bytes = cx.fs.read(&safe, ProjectFsBoundedReadOptions::new(CAP)).await?;
    let size = info.size.max(bytes.len() as i64);
    cx.reply.send_json(&FsReadResponse { path: safe, content: buffer::to_utf8(&bytes), size, truncated: size > CAP })
}

async fn raw(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    let Some(info) = cx.stat(&safe).await? else {
        return Err(fs_error("ENOENT", &format!("no such file or directory, stat '{safe}'")));
    };
    if info.kind != BoxFsKind::File {
        return cx.refuse(400, "FS_ERROR", "Not a file.");
    }
    let max = cx.deps.raw_max_bytes;
    let too_large = || cx.refuse(413, "FS_TOO_LARGE", &format!("File exceeds the {} MB preview limit.", max / (1024 * 1024)));
    if info.size > max {
        return too_large();
    }
    // One byte past the cap: a file that grew since the stat is refused, never cut.
    let bytes = cx.fs.read(&safe, ProjectFsBoundedReadOptions::new(max + 1)).await?;
    if bytes.len() as i64 > max {
        return too_large();
    }
    cx.reply.header("X-Content-Type-Options", "nosniff").type_("application/octet-stream").send(Payload::Buffer(bytes))
}

async fn archive(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    cx.reply.send_json(&list_box_archive_entries(&cx.fs, &safe).await?)
}

/// A box project's parquet file, read in ranges.
#[derive(Clone)]
struct BoxParquetFile {
    fs: BoxProjectFs,
    path: String,
    byte_length: i64,
    mtime_ms: f64,
}
#[async_trait(?Send)]
impl AsyncBuffer for BoxParquetFile {
    fn byte_length(&self) -> u64 {
        self.byte_length as u64
    }
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes> {
        let (start, stop) = (start as i64, (end as i64).min(self.byte_length));
        let options = ProjectFsBoundedReadOptions { offset: Some(start), ..ProjectFsBoundedReadOptions::new((stop - start).max(0)) };
        self.fs.read(&self.path, options).await
    }
}
#[async_trait(?Send)]
impl ParquetSource for BoxParquetFile {
    fn key(&self) -> String {
        format!("box:{}:{}", self.fs.box_id(), self.path)
    }
    async fn open(&self) -> Result<Rc<dyn AsyncBuffer>> {
        Ok(Rc::new(cached_async_buffer(self.clone(), None)))
    }
    async fn mtime_ms(&self) -> Result<f64> {
        Ok(self.mtime_ms)
    }
}

async fn parquet(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain_query().await?;
    let Some(info) = cx.stat(&safe).await? else {
        return Err(fs_error("ENOENT", &format!("no such file or directory, stat '{safe}'")));
    };
    if info.kind != BoxFsKind::File {
        return cx.refuse(400, "FS_ERROR", "Not a file.");
    }
    let number = |name: &str| cx.request.query_str(name).map(|value| num::number(&value));
    let options =
        ParquetWindowOptions { offset: number("offset"), limit: number("limit"), order_by: cx.request.query_str("orderBy"), desc: cx.flag("desc") };
    let file = BoxParquetFile { fs: cx.fs.clone(), path: safe.clone(), byte_length: info.size, mtime_ms: info.mtime_ms };
    cx.reply.send_json(&read_parquet_window(&safe, options, Some(&file)).await?)
}

async fn capabilities(cx: &RouteContext) -> Result<Payload> {
    let tools = box_tools(&cx.fs).await?;
    let zip = zip_tool_of(&tools);
    cx.reply.send_json(&FsCapabilitiesResponse {
        folder_zip: zip.is_some(),
        zip_tool: zip.map(|zip| zip.bin),
        archive_tool: Some(tools.seven_zip.or(tools.bsdtar)),
        regex_search: Some(tools.rg),
    })
}

async fn download(cx: &RouteContext) -> Result<Payload> {
    let safe = match cx.contain_query().await {
        Ok(safe) => safe,
        Err(error) => return cx.send_error(&error),
    };
    let info = match cx.stat(&safe).await {
        Err(error) if error.is::<BoxFsUnavailableError>() => return cx.send_error(&error),
        info => info.ok().flatten(),
    };
    let Some(info) = info else { return cx.refuse(404, "FS_ERROR", "Not found.") };
    let name = posix::basename(&safe);

    match info.kind {
        BoxFsKind::File => {
            // The response closing (done, or the client gone) ends the box read; after a full transfer it is a no-op.
            let (signal, _) = abort_on_close(&cx.reply);
            // Bounded by the range sent as Content-Length: a file grown since is cut there, and a box sending more fails the read.
            let open = |range: orq_root_2::download::ByteRange| {
                let options = ProjectFsReadOptions { offset: Some(range.start), length: Some(range.end - range.start + 1), signal: Some(signal) };
                cx.fs.read_stream(&safe, options)
            };
            cx.answer(send_file_download(&cx.reply, cx.request.header("range").as_deref(), &name, info.size, open).await)
        }
        BoxFsKind::Dir => {
            let child = match spawn_box_dir_zip(&cx.fs, &safe).await {
                Ok(child) => child,
                Err(error) => return cx.send_error(&error),
            };
            let Some(child) = child else { return cx.refuse(501, "FS_UNSUPPORTED", "No zip tool (bsdtar/zip/7z) in the project's box.") };
            cx.reply.hijack();
            let response = cx.reply.raw();
            response.write_head(
                200,
                [
                    ("content-type", "application/zip"),
                    ("content-disposition", content_disposition(&format!("{name}.zip")).as_str()),
                    ("x-content-type-options", "nosniff"),
                    ("cache-control", "no-cache"),
                ],
            )?;
            // As on the host: a failed or killed zip tool means a truncated zip, so the transfer must fail visibly.
            child.stdout().pipe_no_end(response);
            child.stderr().resume();
            // The process, until it ended.
            let running = Rc::new(RefCell::new(Some(child.clone())));
            let (failed, ended) = (response.clone(), running.clone());
            child.on_error(move |_| {
                ended.take();
                failed.destroy();
            });
            let (answer, ended, stdout) = (response.clone(), running.clone(), child.stdout());
            child.on_exit(move |code, _| {
                ended.take();
                if code != Some(0) {
                    answer.destroy();
                } else if stdout.readable_ended() {
                    answer.end();
                } else {
                    let answer = answer.clone();
                    stdout.once_end(move || answer.end());
                }
            });
            response.on_close(move || {
                let child = running.borrow().clone();
                if let Some(child) = child {
                    child.kill(None);
                }
            });
            Ok(Payload::Reply)
        }
        _ => cx.refuse(400, "FS_ERROR", "Not a file or folder."),
    }
}

async fn write(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain(&cx.body_str("path")).await?;
    let existing = cx.stat(&safe).await?;
    if existing.as_ref().is_some_and(|existing| existing.kind == BoxFsKind::Dir) {
        return Err(fs_error("EISDIR", &format!("illegal operation on a directory, open '{safe}'")));
    }
    // The box writes temp + rename: keep the file's own permissions, as an in-place write would.
    let options = ProjectFsWriteOptions { mode: existing.map(|existing| existing.mode & 0o7777), ..Default::default() };
    cx.fs.write_file(&safe, cx.body_str("content").into(), options).await?;
    cx.ok()
}

async fn create(cx: &RouteContext) -> Result<Payload> {
    let safe = cx.contain(&cx.body_str("path")).await?;
    if cx.body_str("kind") == "dir" {
        cx.mkdir_all(&safe).await?;
    } else {
        cx.mkdir_all(&posix::dirname(&safe)).await?;
        // The box link has no exclusive create: an empty temp file takes the name.
        let tmp = upload_temp_path(&posix::dirname(&safe));
        let placed = async {
            cx.fs.write_file(&tmp, "".into(), ProjectFsWriteOptions::default()).await?;
            place_exclusive(cx, &tmp, &safe).await
        };
        let placed = placed.await;
        if !matches!(placed, Ok(true)) {
            cx.discard(&tmp).await;
        }
        if !placed? {
            return Err(fs_error("EEXIST", &format!("file already exists, open '{safe}'")));
        }
    }
    cx.ok()
}

async fn rename(cx: &RouteContext) -> Result<Payload> {
    let new_name = str16::trim(&cx.body_str("newName")).to_owned();
    if new_name.contains(['\\', '/']) || is_dots(&new_name) {
        return cx.refuse(400, "INVALID_REQUEST", "newName must be a plain file or folder name.");
    }
    cx.answer(rename_to(cx, &new_name).await)
}
async fn rename_to(cx: &RouteContext, new_name: &str) -> Result<Payload> {
    let resolved_path = posix::resolve(&[&cx.body_str("path")]);
    if resolved_path == cx.project_root {
        // The project row and every store are keyed by this path; its box folder must keep it.
        return cx.refuse(400, "FS_ERROR", "Cannot rename a box project's folder.");
    }
    let parent = cx.contain(&posix::dirname(&resolved_path)).await?;
    let source = posix::join(&[&parent, &posix::basename(&resolved_path)]);
    if new_name == posix::basename(&source) {
        return cx.ok();
    }
    let target = posix::join(&[&parent, new_name]);
    let Some(source_stat) = cx.lstat(&source).await? else {
        return Err(fs_error("ENOENT", &format!("no such file or directory, lstat '{source}'")));
    };
    if let Some(existing) = cx.lstat(&target).await? {
        // Same entry (a case-only rename on a case-insensitive box): its identity while the folder doesn't list the new name too (another
        // hard link), or on a box that reports none (Windows), the same name but for case.
        let same_entry = match (&existing.identity, &source_stat.identity) {
            (Some(existing), Some(source)) => existing == source && !cx.fs.readdir(&parent).await?.iter().any(|entry| entry.name == new_name),
            _ => cx.fs.connection.sys().os != BoxOs::Linux && new_name.to_lowercase() == posix::basename(&source).to_lowercase(),
        };
        if !same_entry {
            return cx.refuse(409, "FS_EXISTS", &format!("A file or folder named \"{new_name}\" already exists."));
        }
    }
    cx.fs.rename(&source, &target, Default::default()).await?;
    cx.ok()
}

/// An upload being stored.
struct Upload<'a> {
    dest_dir: &'a str,
    segments: Vec<&'a str>,
    on_conflict: &'a str,
    /// Its temp file, once named.
    tmp: RefCell<Option<String>>,
    /// Bytes received.
    counter: Rc<Cell<i64>>,
}

async fn upload(cx: &RouteContext) -> Result<Payload> {
    let query = cx.request.query();
    let refuse = |status: i64, code: &str, message: &str| refuse_upload(&cx.reply, status, code, message);
    let on_conflict = query.value("onConflict").map_or(Some("error"), |value| value.as_str());
    let Some(on_conflict @ ("error" | "overwrite" | "rename")) = on_conflict else {
        return refuse(400, "INVALID_REQUEST", "onConflict must be error, overwrite or rename.");
    };
    let dest_dir = query.get("destDir").unwrap_or_default();
    if !is_inside_or_same(&cx.project_root, &posix::resolve(&[dest_dir])) {
        // The file would land in a box project from outside it (a folder upload into its workspace).
        let message = "Upload into a box project from its own folder: destDir must be the project or a folder inside it.";
        return refuse(400, "INVALID_REQUEST", message);
    }
    let segments = path_segments(query.get("relativePath").unwrap_or_default());
    if segments.is_empty() || segments.iter().any(|segment| is_dots(segment)) {
        return refuse(400, "INVALID_REQUEST", "relativePath is invalid.");
    }
    let too_large = || refuse(413, "UPLOAD_TOO_LARGE", Error::from(UploadTooLargeError::new()).message());
    if declared_length_exceeds_cap(&cx.request.headers()) {
        return too_large();
    }
    let upload = Upload { dest_dir, segments, on_conflict, tmp: RefCell::default(), counter: Rc::default() };
    let error = match store_upload(cx, &upload).await {
        Ok(answer) => return Ok(answer),
        Err(error) => error,
    };
    if let Some(tmp) = upload.tmp.take() {
        cx.discard(&tmp).await;
    }
    if let Some(error) = error.downcast_ref::<BoxFsUnavailableError>() {
        return refuse(error.status(), error.code.as_str(), &error.message);
    }
    if error.is::<FsSandboxError>() {
        return refuse(403, "FS_FORBIDDEN", error.message());
    }
    // The box link may wrap the body's own error: the byte count tells the cap apart.
    if is_upload_too_large(&error) || upload.counter.get() > MAX_UPLOAD_BYTES {
        return too_large();
    }
    let status = if errno_of(&error) == Some("ENOSPC") { 507 } else { 400 };
    refuse(status, "FS_ERROR", &host_message(&cx.fs, error.message()))
}
async fn store_upload(cx: &RouteContext, upload: &Upload<'_>) -> Result<Payload> {
    let leaf = upload.segments.last().copied().unwrap_or_default();
    let conflict = |kind: FsUploadConflictKind| {
        cx.reply.send_json(&FsUploadResponse { name: leaf.to_owned(), conflict: Some(true), conflict_kind: Some(kind), ..Default::default() })
    };
    // A file where the path needs a folder: no other name in that folder can land.
    let is_type_clash = |error: &Error| matches!(errno_of(error), Some("ENOTDIR" | "EEXIST"));
    let safe_dir = cx.contain(upload.dest_dir).await?;
    let target = cx.contain(&posix::join(&[&[safe_dir.as_str()], upload.segments.as_slice()].concat())).await?;
    match cx.mkdir_all(&safe_dir).await {
        Err(error) if is_type_clash(&error) => {
            cx.reply.header("connection", "close"); // body unread
            return conflict(FsUploadConflictKind::Parent);
        }
        made => made?,
    }
    let tmp = upload_temp_path(&safe_dir);
    upload.tmp.replace(Some(tmp.clone()));
    let body = capped_upload_body(cx.request.raw(), upload.counter.clone());
    cx.fs.write_file(&tmp, body.into(), ProjectFsWriteOptions::default()).await?;
    let size = upload.counter.get();
    let stored = |path: String, name: String| cx.reply.send_json(&FsUploadResponse { path, name, size, ..Default::default() });

    match cx.mkdir_all(&posix::dirname(&target)).await {
        Err(error) if is_type_clash(&error) => {
            cx.discard(&tmp).await;
            return conflict(FsUploadConflictKind::Parent);
        }
        made => made?,
    }

    match upload.on_conflict {
        "error" => {
            if !place_exclusive(cx, &tmp, &target).await? {
                let is_dir = cx.stat(&target).await?.is_some_and(|existing| existing.kind == BoxFsKind::Dir);
                cx.discard(&tmp).await;
                return conflict(if is_dir { FsUploadConflictKind::Dir } else { FsUploadConflictKind::File });
            }
            stored(target, leaf.to_owned())
        }
        "rename" => {
            for _ in 0..MAX_UPLOAD_RENAME_ATTEMPTS {
                let renamed = next_available_name(&target, async |path| Ok(cx.lstat(path).await?.is_none())).await?;
                if place_exclusive(cx, &tmp, &renamed).await? {
                    let name = posix::basename(&renamed);
                    return stored(renamed, name);
                }
            }
            Err(Error::new("No free name for the uploaded file."))
        }
        // "overwrite": the rename replaces a file; a directory there fails (FS_ERROR).
        _ => {
            cx.fs.rename(&tmp, &target, Default::default()).await?;
            stored(target, leaf.to_owned())
        }
    }
}

/// A symlink is deleted itself, never what it points to: only the parent is realpath'd, as in [`rename_to`].
async fn delete(cx: &RouteContext) -> Result<Payload> {
    let path = cx.request.query_str("path").unwrap_or_default();
    let resolved_path = posix::resolve(&[&path]);
    if resolved_path == cx.project_root {
        return cx.refuse(400, "FS_ERROR", "Delete the project to remove a box project's folder.");
    }
    let safe = posix::join(&[&cx.contain(&posix::dirname(&resolved_path)).await?, &posix::basename(&resolved_path)]);
    (cx.deps.close_under)(safe.clone(), resolved_path).await?;
    cx.fs.rm(&safe, ProjectFsRmOptions { recursive: true, force: false }).await?;
    cx.ok()
}

/// Move the written `tmp` to `target` only while nothing is there. False when the name is taken (`tmp` is then left for the caller).
async fn place_exclusive(cx: &RouteContext, tmp: &str, target: &str) -> Result<bool> {
    // An older `orq-agent` ignores `no_replace`: the check keeps it from replacing what is already there.
    if cx.lstat(target).await?.is_some() {
        return Ok(false);
    }
    match cx.fs.rename(tmp, target, ProjectFsRenameOptions { no_replace: true }).await {
        Err(error) if errno_of(&error) == Some("EEXIST") => Ok(false),
        renamed => renamed.map(|()| true),
    }
}

fn is_inside_or_same(root: &str, path: &str) -> bool {
    path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || root.ends_with('/') || rest.starts_with('/'))
}

/// `path` with its deepest existing ancestor realpath'd ON THIS HOST (what the host handlers would touch). The desktop routes refuse
/// a path that leads into a box project the same way.
pub async fn host_realpath(path: &str) -> String {
    let mut ancestor = path.to_owned();
    loop {
        if let Ok(real) = rt::fs::realpath(&ancestor).await {
            let tail = posix::relative(&ancestor, path);
            return if tail.is_empty() { real } else { posix::join(&[&real, &tail]) };
        }
        let parent = posix::dirname(&ancestor);
        if parent == ancestor {
            return path.to_owned();
        }
        ancestor = parent;
    }
}

/// Route `/api/fs/*` requests for box-project paths to the box (see the module doc). Registered once per app; host paths fall through
/// to the host handlers.
///
/// A path is located as the host handler would resolve it (relative to the daemon's cwd). One that reads as a host path but resolves
/// on this host into a box project (a symlink to its folder, `..` through one) is refused: the host handler would act on the
/// project's empty stub, and the box handler only takes the project's own spelling.
pub fn register_box_fs_routing(app: &Fastify, deps: BoxFsRoutingDeps) {
    app.pre_handler(move |request, reply| route_request(deps.clone(), request, reply));
}

async fn route_request(deps: BoxFsRoutingDeps, request: Request, reply: Reply) -> Result<Payload> {
    let method = request.method();
    let method = if method == "HEAD" { "GET" } else { &method };
    let Some(route) = request.route_options().url.and_then(|url| BoxRoute::of(method, &url)) else { return Ok(Payload::Undefined) };
    let Some(target) = route.target(&request)? else { return Ok(Payload::Undefined) };
    let Some(registry) = (deps.boxes)() else { return Ok(Payload::Undefined) };
    let refuse = |status: i64, code: &str, message: &str| match route {
        BoxRoute::Upload => refuse_upload(&reply, status, code, message),
        _ => reply.code(status).send(json!({ "code": code, "message": message })),
    };
    let resolved = posix::resolve(&[target.as_str().ok_or_else(|| json::not_a_string("paths[0]", Some(&target)))?]);
    // `None`: a host path that leads into a box project.
    let located = async {
        let location = locate_project_fs(Some(&*registry), &resolved)?;
        let leads_into_box = matches!(location, ProjectFsLocation::Host)
            && matches!(locate_project_fs(Some(&*registry), &host_realpath(&resolved).await)?, ProjectFsLocation::Box { .. });
        Ok::<_, Error>((!leads_into_box).then_some(location))
    };
    let location = match located.await {
        Ok(Some(location)) => location,
        Ok(None) => return refuse(403, "FS_FORBIDDEN", "This path leads into a box project through a link: use the project's own path."),
        Err(error) => match error.downcast_ref::<BoxFsUnavailableError>() {
            Some(unavailable) => return refuse(unavailable.status(), unavailable.code.as_str(), &unavailable.message),
            None => return Err(error),
        },
    };
    let ProjectFsLocation::Box { project_root, fs, .. } = location else { return Ok(Payload::Undefined) };
    route.serve(&RouteContext { request, reply, fs, project_root, deps }).await
}
