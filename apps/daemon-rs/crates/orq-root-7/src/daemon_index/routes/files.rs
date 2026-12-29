//! The file API: listing, search, previews, downloads, edits and project uploads, all inside the fs root. A path in a box project is
//! answered by its box before these handlers run.
use super::{answer, body, fs_error, on, refuse, text};
use crate::daemon_index::RAW_MAX_BYTES;
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::uploads::{file_on_folder_path, list_files, place_exclusive};
use fastify::{Payload, Reply, Request};
use orq_api_5::api_pkg::{FsCapabilitiesResponse, FsReadResponse, FsUploadConflictKind, FsUploadResponse};
use orq_boxes_remote_2::boxes::remote::fs::routes::{BoxFsRoutingDeps, register_box_fs_routing};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root, rename_target_taken};
use orq_root_2::archive::list_archive_entries;
use orq_root_2::download::{send_file_download, send_folder_zip};
use orq_root_2::search::{FsSearchError, ListProjectFilesOptions, SearchProjectFilesOptions, list_project_files, search_project_files};
use orq_root_2::zip::resolve_zip_tool;
use orq_root_5::fs_path_query::fs_path_from_query;
use orq_root_5::parquet::{ParquetWindowOptions, read_parquet_window};
use orq_root_5::upload_stream::{
    MAX_UPLOAD_RENAME_ATTEMPTS, UploadTooLargeError, accept_raw_body, declared_length_exceeds_cap, discard_upload, next_available_name, receive_upload,
    refuse_upload, upload_temp_path,
};
use rt::abort::{AbortController, AbortSignal};
use rt::http::HeaderValue;
use rt::fs::{MkdirOptions, ReadStreamOptions, RmOptions, WriteFileOptions, create_read_stream};
use rt::json::{Value, truthy_opt};
use rt::path::{basename, dirname, join, resolve};
use rt::{Error, Result, fs, json, num, str16};
use serde_json::{Map, json};
use std::future::Future;
use std::rc::Rc;

/// The `/api/fs` routes and the hook that relays box paths.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    let (boxes, resolved, close) = (ctx.services.box_registry.clone(), ctx.resolved.clone(), ctx.clone());
    register_box_fs_routing(
        app,
        BoxFsRoutingDeps {
            boxes: Rc::new(move || boxes.clone()),
            fs_root: Rc::new(move || resolved.fs_root()),
            raw_max_bytes: RAW_MAX_BYTES,
            close_under: Rc::new(move |safe, raw| {
                let ctx = close.clone();
                Box::pin(async move { ctx.close_tree_users(&safe, &raw).await })
            }),
        },
    );

    app.get("/api/fs", on(ctx, list));
    // Recursive file listing for search / quick-open, and content search across a project subtree.
    app.get("/api/fs/files", on(ctx, list_tree));
    app.get("/api/fs/search", on(ctx, search));
    app.get("/api/fs/read", on(ctx, read));
    app.get("/api/fs/raw", on(ctx, raw));
    app.get("/api/fs/archive", on(ctx, archive));
    app.get("/api/fs/parquet", on(ctx, parquet));
    // Whether the server can zip a folder for download (a zip tool is on PATH). A single-file download never needs one.
    app.get("/api/fs/capabilities", |_, _| async {
        let tool = resolve_zip_tool();
        answer(&FsCapabilitiesResponse { folder_zip: tool.is_some(), zip_tool: tool.map(|tool| tool.bin), ..FsCapabilitiesResponse::default() })
    });
    // Also accepts ?token= (see the bearer hook), so a native <a download> works without a header.
    app.get("/api/fs/download", on(ctx, download));
    app.put("/api/fs/write", on(ctx, write));
    app.post("/api/fs/create", on(ctx, create));
    app.post("/api/fs/rename", on(ctx, rename));
    let upload_ctx = ctx.clone();
    let _ = app.register(move |scope| async move {
        accept_raw_body(&scope);
        scope.post("/api/fs/upload", on(&upload_ctx, upload));
        Ok(())
    });
    app.delete("/api/fs", on(ctx, delete));
}

fn path_required(reply: &Reply) -> Result<Payload> {
    refuse(reply, 400, "INVALID_REQUEST", "path required.")
}

/// The checked path, or the refusal of it.
async fn checked(ctx: &ServerContext, path: &str) -> Result<String> {
    assert_inside_fs_root(&ctx.resolved.fs_root(), path).await
}

async fn list(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(path) = fs_path_from_query(&request.query()) else { return path_required(&reply) };
    match async { list_files(&ctx.resolved.fs_root(), &checked(&ctx, &path).await?, &resolve(&[&path])).await }.await {
        Ok(entries) => answer(&entries),
        Err(error) => fs_error(&reply, &error),
    }
}

/// Run a listing that stops when the client goes away, and answer it: nothing once it went.
async fn abortable<T: serde::Serialize, F: Future<Output = Result<T>>>(reply: &Reply, run: impl FnOnce(AbortSignal) -> F) -> Result<Payload> {
    let abort = Rc::new(AbortController::new());
    let on_close = {
        let abort = abort.clone();
        reply.raw().on_close(move || abort.abort())
    };
    let result = run(abort.signal()).await;
    let answered = match result {
        Ok(value) => answer(&value),
        Err(_) if abort.signal().aborted() => Ok(Payload::Undefined),
        Err(error) => match error.downcast_ref::<FsSearchError>() {
            Some(refusal) => {
                let mut body = Map::from_iter([("code".to_owned(), json!(refusal.code)), ("message".to_owned(), json!(error.message()))]);
                if let Some(field) = refusal.field {
                    body.insert("field".to_owned(), json!(field.as_str()));
                }
                reply.code(refusal.status).send(Value::Object(body))
            }
            None => fs_error(reply, &error),
        },
    };
    on_close.off();
    answered
}

async fn list_tree(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(path) = fs_path_from_query(&query) else { return path_required(&reply) };
    abortable(&reply, |signal| async move {
        let safe = checked(&ctx, &path).await?;
        let options = ListProjectFilesOptions { include_ignored: query.get("includeIgnored") == Some("1"), signal: Some(signal), ..Default::default() };
        list_project_files(&safe, options).await
    })
    .await
}

async fn search(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let q = query.value("q").map(ToString::to_string).filter(|q| !q.is_empty());
    let (Some(path), Some(q)) = (fs_path_from_query(&query), q) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and q required.");
    };
    abortable(&reply, |signal| async move {
        let safe = checked(&ctx, &path).await?;
        let on = |name: &str| query.get(name) == Some("1");
        let given = |name: &str| match query.value(name) {
            Some(HeaderValue::Many(_)) => Err(Error::type_error(format!("{name}?.trim is not a function"))),
            value => Ok(value.map(ToString::to_string)),
        };
        // The search engine is deliberately NOT read from the query: picking it is an internal/test seam, never client-controlled.
        let options = SearchProjectFilesOptions {
            query: q,
            case_sensitive: on("caseSensitive"),
            whole_word: on("wholeWord"),
            regex: on("regex"),
            include: given("include")?,
            exclude: given("exclude")?,
            max_results: query.get("maxResults").map(Value::from),
            include_ignored: on("includeIgnored"),
            signal: Some(signal),
        };
        search_project_files(&ctx.resolved.fs_root(), &safe, options).await
    })
    .await
}

/// A file's text content (capped at 1 MB).
async fn read(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    const CAP: i64 = 1024 * 1024;
    let Some(path) = fs_path_from_query(&request.query()) else { return path_required(&reply) };
    let content = async {
        let safe = checked(&ctx, &path).await?;
        let info = fs::stat(&safe).await?;
        let head = create_read_stream(&safe, ReadStreamOptions { end: Some(CAP - 1), ..Default::default() }).collect_bytes().await?;
        let size = info.size.max(head.len() as i64);
        Ok::<_, Error>(FsReadResponse { path: safe, content: String::from_utf8_lossy(&head).into_owned(), size, truncated: size > CAP })
    };
    match content.await {
        Ok(content) => answer(&content),
        Err(error) => fs_error(&reply, &error),
    }
}

/// A file's RAW bytes (binary-safe, no decode) for the preview viewers. The client picks the real MIME and rewraps the bytes in a typed
/// Blob, so octet-stream here is both safe and sufficient.
async fn raw(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(path) = fs_path_from_query(&request.query()) else { return path_required(&reply) };
    let answered = async {
        let safe = checked(&ctx, &path).await?;
        let info = fs::stat(&safe).await?;
        if !info.is_file() {
            return refuse(&reply, 400, "FS_ERROR", "Not a file.");
        }
        if info.size > RAW_MAX_BYTES {
            return refuse(&reply, 413, "FS_TOO_LARGE", &format!("File exceeds the {} MB preview limit.", RAW_MAX_BYTES / (1024 * 1024)));
        }
        let buffer = fs::read_file(&safe).await?;
        reply.header("X-Content-Type-Options", "nosniff").type_("application/octet-stream").send(buffer)
    };
    answered.await.or_else(|error| fs_error(&reply, &error))
}

/// An archive's contents (no extraction) for the preview viewer.
async fn archive(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(path) = fs_path_from_query(&request.query()) else { return path_required(&reply) };
    match checked(&ctx, &path).await {
        Ok(safe) => answer(&list_archive_entries(&safe).await),
        Err(error) => fs_error(&reply, &error),
    }
}

/// A parquet file's schema and a window of rows for the preview viewer. Windowed here (no file-size cap); a sort is served from a cached
/// row order after the first scan.
async fn parquet(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(path) = fs_path_from_query(&query) else { return path_required(&reply) };
    let answered = async {
        let safe = checked(&ctx, &path).await?;
        if !fs::stat(&safe).await?.is_file() {
            return refuse(&reply, 400, "FS_ERROR", "Not a file.");
        }
        let options = ParquetWindowOptions {
            offset: query.value("offset").map(|offset| num::number(&offset.to_string())),
            limit: query.value("limit").map(|limit| num::number(&limit.to_string())),
            order_by: query.value("orderBy").map(ToString::to_string),
            desc: query.get("desc") == Some("1"),
        };
        answer(&read_parquet_window(&safe, options, None).await?)
    };
    answered.await.or_else(|error| fs_error(&reply, &error))
}

/// A file (streamed, uncapped) or a folder (zipped on the fly via a host tool, streamed). Distinct from `/api/fs/raw`, the capped in-memory
/// inline preview.
async fn download(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(path) = fs_path_from_query(&request.query()) else { return path_required(&reply) };
    let safe = match checked(&ctx, &path).await {
        Ok(safe) => safe,
        Err(error) => return fs_error(&reply, &error),
    };
    let Ok(info) = fs::stat(&safe).await else { return refuse(&reply, 404, "FS_ERROR", "Not found.") };
    let name = basename(&safe);
    if info.is_file() {
        return send_file_download(&reply, request.header("range").as_deref(), &name, info.size, |range| async move {
            Ok(create_read_stream(&safe, ReadStreamOptions { start: Some(range.start), end: Some(range.end), ..Default::default() }))
        })
        .await;
    }
    if info.is_directory() {
        if !send_folder_zip(&request, &reply, &safe, &name)? {
            return refuse(&reply, 501, "FS_UNSUPPORTED", "No zip tool (bsdtar/zip/7z) on the server PATH.");
        }
        return Ok(Payload::Undefined);
    }
    refuse(&reply, 400, "FS_ERROR", "Not a file or folder.")
}

/// The handler's `{ ok: true }`, or its error's answer.
fn done(reply: &Reply, result: Result<Option<Payload>>) -> Result<Payload> {
    match result {
        Ok(refused) => Ok(refused.unwrap_or_else(|| json!({ "ok": true }).into())),
        Err(error) => fs_error(reply, &error),
    }
}

/// Save a file's text content.
async fn write(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let (true, Some(content)) = (truthy_opt(body.get("path")), text(&body, "content")) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and content required.");
    };
    let Some(path) = text(&body, "path") else { return path_required(&reply) };
    let written = async {
        let safe = checked(&ctx, path).await?;
        fs::write_file(&safe, content).await?;
        Ok(None)
    };
    done(&reply, written.await)
}

/// Create a file or directory.
async fn create(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let (true, Some(kind @ ("file" | "dir"))) = (truthy_opt(body.get("path")), text(&body, "kind")) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and kind required.");
    };
    let Some(path) = text(&body, "path") else { return path_required(&reply) };
    let created = async {
        let safe = checked(&ctx, path).await?;
        if kind == "dir" {
            fs::mkdir(&safe, MkdirOptions::RECURSIVE).await?;
            ctx.notify_workspaces_changed(&dirname(&safe)).await;
        } else {
            fs::mkdir(&dirname(&safe), MkdirOptions::RECURSIVE).await?;
            fs::write_file_with(&safe, "", WriteFileOptions::default().flag("wx")).await?;
        }
        Ok(None)
    };
    done(&reply, created.await)
}

/// Rename a file or directory in place (same parent dir, not a move). A name conflict is a 409 FS_EXISTS (not FS_ERROR), so the client
/// keeps its inline editor open.
///
/// The sandbox check realpaths the PARENT dir only, keeping the leaf literal: realpathing the entry itself would follow a symlink and rename
/// its target, and on a case-insensitive FS it folds a case-only rename back to the on-disk casing, a silent no-op. `rename_target_taken`
/// still lets a case-only rename of the same entry through while a real occupant is a 409. Sessions running inside a renamed dir are left
/// alone: their cwd follows the inode.
async fn rename(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let new_name = str16::trim(text(&body, "newName").unwrap_or(""));
    if !truthy_opt(body.get("path")) || new_name.is_empty() {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and newName required.");
    }
    let Some(path) = text(&body, "path") else { return path_required(&reply) };
    if new_name.contains(['\\', '/']) || new_name == "." || new_name == ".." {
        return refuse(&reply, 400, "INVALID_REQUEST", "newName must be a plain file or folder name.");
    }
    let renamed = async {
        let fs_root = ctx.resolved.fs_root();
        let real_root = fs::realpath(&fs_root).await.unwrap_or_else(|_| resolve(&[&fs_root]));
        let resolved_path = resolve(&[path]);
        if resolved_path == real_root || resolved_path == resolve(&[&ctx.resolved.fs_root()]) {
            return refuse(&reply, 400, "FS_ERROR", "Cannot rename the workspaces root.").map(Some);
        }
        let parent = checked(&ctx, &dirname(&resolved_path)).await?;
        let source = join(&[&parent, &basename(&resolved_path)]);
        if new_name == basename(&source) {
            return Ok(None);
        }
        // A single validated segment inside the sandboxed parent: inside the fs root by construction, so no second realpath (which would
        // reintroduce the symlink-follow and case-folding problems above).
        let target = join(&[&parent, new_name]);
        // A missing source fails: FS_ERROR below.
        if rename_target_taken(&source, &target).await? {
            return refuse(&reply, 409, "FS_EXISTS", &format!("A file or folder named \"{new_name}\" already exists.")).map(Some);
        }
        fs::rename(&source, &target).await?;
        ctx.notify_workspaces_changed(&parent).await;
        Ok(None)
    };
    done(&reply, renamed.await)
}

/// Whether making a folder failed because a path segment is already a FILE.
fn blocked_by_file(error: &Error) -> bool {
    matches!(error.code(), Some("ENOTDIR" | "EEXIST"))
}

/// Upload one file into the project tree (a folder is many requests). The file arrives as a RAW application/octet-stream body with the
/// metadata in the query string; it is streamed to a temp file beside its destination and renamed into place, so memory stays flat whatever
/// the size, and `receive_upload` enforces the shared cap rather than a body limit.
///
/// A target that exists is decided AFTER the body has been received: it comes back as `{ conflict: true, conflictKind: "file" | "dir" }`
/// (200, NOT an error), so the client can prompt; "overwrite"/"rename" act only on an explicit user choice, and "error"/"rename" place the
/// file exclusively. A FILE where the path needs a folder is `conflictKind: "parent"`, told before the body is read when it is already
/// there. The joined final path is re-sanitized and sandbox-checked, so nothing escapes the fs root.
async fn upload(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let (Some(dest_dir), Some(relative_path)) = (json::non_empty(query.get("destDir")), json::non_empty(query.get("relativePath"))) else {
        return refuse_upload(&reply, 400, "INVALID_REQUEST", "destDir and relativePath required.");
    };
    let on_conflict = if query.has("onConflict") { query.get("onConflict").unwrap_or("") } else { "error" };
    if !matches!(on_conflict, "error" | "overwrite" | "rename") {
        return refuse_upload(&reply, 400, "INVALID_REQUEST", "onConflict must be error, overwrite or rename.");
    }
    // The sandbox check below is authoritative; this is defense in depth + a clean 400 for obvious garbage.
    let segments: Vec<String> = relative_path.split(['\\', '/']).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    let leaf = match segments.last() {
        Some(leaf) if !segments.iter().any(|s| s == "." || s == "..") => leaf.clone(),
        _ => return refuse_upload(&reply, 400, "INVALID_REQUEST", "relativePath is invalid."),
    };
    if declared_length_exceeds_cap(&request.headers()) {
        return refuse_upload(&reply, 413, "UPLOAD_TOO_LARGE", Error::from(UploadTooLargeError::new()).message());
    }

    let mut tmp = None;
    let stored = store_upload(&ctx, &request, &reply, Upload { dest_dir, on_conflict, segments: &segments, leaf: &leaf }, &mut tmp).await;
    let error = match stored {
        Ok(stored) => return answer(&stored),
        Err(error) => error,
    };
    if let Some(tmp) = tmp {
        discard_upload(&tmp).await;
    }
    if error.is::<FsSandboxError>() {
        return refuse_upload(&reply, 403, "FS_FORBIDDEN", error.message());
    }
    if error.is::<UploadTooLargeError>() {
        return refuse_upload(&reply, 413, "UPLOAD_TOO_LARGE", error.message());
    }
    refuse(&reply, if error.code() == Some("ENOSPC") { 507 } else { 400 }, "FS_ERROR", error.message())
}

struct Upload<'a> {
    dest_dir: &'a str,
    on_conflict: &'a str,
    segments: &'a [String],
    leaf: &'a str,
}

/// Receive the body and put it in place. `tmp`: the temp file, once there may be one.
async fn store_upload(ctx: &ServerContext, request: &Request, reply: &Reply, upload: Upload<'_>, tmp: &mut Option<String>) -> Result<FsUploadResponse> {
    let Upload { dest_dir, on_conflict, segments, leaf } = upload;
    let conflict =
        |kind| FsUploadResponse { path: String::new(), name: leaf.to_owned(), size: 0, conflict: Some(true), conflict_kind: Some(kind) };
    let safe_dir = checked(ctx, dest_dir).await?;
    let mut parts = vec![safe_dir.as_str()];
    parts.extend(segments.iter().map(String::as_str));
    let requested = join(&parts);
    let followed = checked(ctx, &requested).await?;
    // Only "overwrite" writes through a link at the name: to the others the link is an entry like any.
    let target = if on_conflict == "overwrite" { followed } else { join(&[&checked(ctx, &dirname(&requested)).await?, leaf]) };

    // The temp file lives in the destination dir (same filesystem as the target, so the final rename is atomic). A file/dir type clash on the
    // way is a conflict the client resolves (Skip / Keep both), not an error. Refusing here leaves the body unread, so the connection closes.
    if let Err(error) = fs::mkdir(&safe_dir, MkdirOptions::RECURSIVE).await {
        if blocked_by_file(&error) {
            reply.header("connection", "close");
            return Ok(conflict(FsUploadConflictKind::Parent));
        }
        return Err(error);
    }
    if file_on_folder_path(&safe_dir, &segments[..segments.len() - 1]).await {
        reply.header("connection", "close");
        return Ok(conflict(FsUploadConflictKind::Parent));
    }
    let tmp = tmp.insert(upload_temp_path(&safe_dir)).as_str();
    let size = receive_upload(request.raw(), tmp, None).await?;

    if let Err(error) = fs::mkdir(&dirname(&target), MkdirOptions::RECURSIVE).await {
        if blocked_by_file(&error) {
            discard_upload(tmp).await;
            return Ok(conflict(FsUploadConflictKind::Parent));
        }
        return Err(error);
    }
    let placed = |path: String, name: String| FsUploadResponse { path, name, size, conflict: None, conflict_kind: None };
    match on_conflict {
        "error" => {
            // Exclusive: an entry that appeared since (another upload's) is never replaced.
            if place_exclusive(tmp, &target).await? {
                return Ok(placed(target, leaf.to_owned()));
            }
            let is_dir = fs::stat(&target).await.is_ok_and(|existing| existing.is_directory());
            discard_upload(tmp).await;
            Ok(conflict(if is_dir { FsUploadConflictKind::Dir } else { FsUploadConflictKind::File }))
        }
        "rename" => {
            for _ in 0..MAX_UPLOAD_RENAME_ATTEMPTS {
                // No entry (a dangling link is one): free.
                let renamed = next_available_name(&target, async |path| Ok(fs::lstat(path).await.is_err())).await?;
                if place_exclusive(tmp, &renamed).await? {
                    let name = basename(&renamed);
                    return Ok(placed(renamed, name));
                }
            }
            Err(Error::new("No free name for the uploaded file."))
        }
        // "overwrite": rename replaces an existing file atomically, and fails with EISDIR on a directory (the client never offers Replace for
        // one).
        _ => {
            fs::rename(tmp, &target).await?;
            Ok(placed(target, leaf.to_owned()))
        }
    }
}

/// Delete a file or directory from the project tree: a non-empty dir too, but a missing path is an error, and so is the sandbox root itself.
/// Like rename, only the PARENT is realpath'd: deleting a symlink removes the link, never the file or folder it points to.
async fn delete(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(path) = json::non_empty(query.get("path")) else { return path_required(&reply) };
    let deleted = async {
        let fs_root = ctx.resolved.fs_root();
        // The root in its configured or its real spelling.
        let real_root = fs::realpath(&fs_root).await.unwrap_or_else(|_| resolve(&[&fs_root]));
        let resolved_path = resolve(&[path]);
        if resolved_path == real_root || resolved_path == resolve(&[&fs_root]) {
            return refuse(&reply, 400, "FS_ERROR", "Cannot delete the workspaces root.").map(Some);
        }
        let parent = checked(&ctx, &dirname(&resolved_path)).await?;
        let safe = join(&[&parent, &basename(&resolved_path)]);
        ctx.close_tree_users(&safe, &resolved_path).await?;
        fs::rm(&safe, RmOptions::RECURSIVE).await?;
        ctx.notify_workspaces_changed(&parent).await;
        Ok(None)
    };
    done(&reply, deleted.await)
}
