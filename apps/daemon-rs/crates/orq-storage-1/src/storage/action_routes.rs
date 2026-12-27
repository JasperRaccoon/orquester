//! Port of apps/daemon/src/storage/action-routes.ts
//!
//! The Storage view's guarded actions (design §4): delete, rename and download any scanned path on the host the service user may touch,
//! outside the /api/fs sandbox; a delete it lacks permission for is finished as root where the host gives it passwordless sudo. Every
//! request is re-judged by the guard against the real filesystem (a symlinked parent is judged where it points), then mirrors its /api/fs
//! sibling: DELETE /api/fs's side effects (closing what is rooted in the tree on every delete, the workspaces notice inside the workspaces
//! root), rename's no-overwrite rule, download's streaming and zip.
use super::errors::format_bytes;
use super::guard::{StorageAction, StorageGuard, StorageGuardCheck};
use super::types::{PathExists, StorageTreeMutations};
use fastify::{Fastify, Fields, Logger, Payload, Reply, Request};
use orq_api_5::api_pkg::{StorageDeleteResponse, StorageErrorCode, StorageNodeKind, StorageRenameResponse, storage_routes};
use orq_root_2::download::{send_file_download, send_folder_zip};
use orq_root_5::fs_path_query::fs_path_from_query;
use rt::fs::{self, FileHandle, ReadStreamOptions, RmOptions, constants};
use rt::json::Value;
use rt::path::{basename, dirname, is_absolute, join, resolve};
use rt::process::{self, SpawnOptions, Stdio};
use rt::{Deferred, Error, LocalBoxFuture, Result, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What [`register_storage_action_routes`] needs.
#[derive(Clone)]
pub struct StorageActionRouteDeps {
    pub guard: Rc<dyn StorageGuard>,
    pub tree: Rc<dyn StorageTreeMutations>,
    /// `(canonical_path, raw_path)`: close the sessions, browser tabs and desktops rooted in a tree about to be deleted (DELETE /api/fs's).
    pub close_tree_users: Rc<dyn Fn(&str, &str) -> LocalBoxFuture<'static, Result<()>>>,
    /// A dir was created/renamed/deleted under this parent dir (a realpath): DELETE /api/fs's and rename's.
    pub notify_workspaces_changed: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<()>>>,
    /// False off Linux: every route answers 501.
    pub supported: bool,
    /// Finishes a delete the service user lacks permission for; `rm -rf` through `sudo -n` when `None`.
    pub remove_as_root: Option<Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<RootRemoval>>>>,
}

/// How a removal as root went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootRemoval {
    /// TS `{ ok: true }`.
    Removed,
    /// The service user can't run the removal as root without a password.
    Unavailable,
    /// It ran and failed.
    Failed { message: String },
}

/// The delete, rename and download routes of the API's `storage_routes`.
pub fn register_storage_action_routes(app: &Fastify, deps: StorageActionRouteDeps) {
    let deps = Rc::new(deps);
    macro_rules! route {
        ($method:ident $path:expr, $act:ident) => {
            let deps = deps.clone();
            app.$method($path, move |request, reply| {
                let deps = deps.clone();
                async move {
                    if !deps.supported {
                        return fail(&reply, 501, StorageErrorCode::StorageUnsupported, "Host storage is only available on Linux.");
                    }
                    let acted = $act(&deps, &request, &reply).await;
                    // What the host refused, in its own words.
                    acted.or_else(|error| fail(&reply, 400, StorageErrorCode::StorageError, error.message()))
                }
            });
        };
    }
    route!(post storage_routes::DELETE, delete);
    route!(post storage_routes::RENAME, rename);
    route!(get storage_routes::DOWNLOAD, download);
}

async fn delete(deps: &StorageActionRouteDeps, request: &Request, reply: &Reply) -> Result<Payload> {
    let body = request.body();
    let confirm = body.get("confirm");
    let Some(path) = valid_path(body.get("path").and_then(Value::as_str)).filter(|_| confirm.is_none_or(Value::is_string)) else {
        return fail(reply, 400, StorageErrorCode::InvalidRequest, "An absolute path (and an optional confirm name) is required.");
    };
    let (target, actions) = match deps.guard.check(StorageAction::Delete, path).await? {
        StorageGuardCheck::Allowed { path, actions, .. } => (path, actions),
        StorageGuardCheck::Refused { status, code, message } => return fail(reply, status, code, &message),
    };
    let name = basename(&target);
    if actions.confirm_delete && confirm.and_then(Value::as_str) != Some(&name) {
        return fail(reply, 400, StorageErrorCode::StorageConfirmMismatch, &format!("Type \"{name}\" to confirm deleting it."));
    }
    // Outside the workspaces root the delete needs the typed confirm. Sessions, tabs and desktops can be rooted anywhere (a project
    // symlinked to /data/proj), so whatever is rooted in the tree is closed first for every delete.
    let in_workspaces = !actions.confirm_delete;
    let freed_bytes = deps.tree.size_of(&target);
    (deps.close_tree_users)(&target, &resolve(&[path])).await?;
    // Without `force`: a path that vanished meanwhile is an error, not a silent no-op. A final symlink is removed itself, never followed
    // (the guard judged the link).
    if let Err(error) = fs::rm(&target, RmOptions::RECURSIVE).await {
        // An entry the service user may not remove (a root container's output, say) is removed as root when the host allows it.
        let as_root = if is_permission_error(&error) {
            Some(match &deps.remove_as_root {
                Some(remove) => remove(&target).await?,
                None => sudo_remove(&target).await?,
            })
        } else {
            None
        };
        if as_root != Some(RootRemoval::Removed) {
            // A recursive rm removes everything it can around an entry it may not touch, so part of the tree may already be gone: let the
            // saved scan follow that part.
            let exists: PathExists = Rc::new(still_exists);
            let freed = keep_tree_in_step(request.log(), deps.tree.apply_partial_delete(&target, exists).await).unwrap_or(0);
            let message = match as_root {
                Some(RootRemoval::Failed { message }) => format!("{}removing it as root failed: {message}", deleted_prefix(freed)),
                _ => partial_delete_message(&error, freed).await,
            };
            return fail(reply, 400, StorageErrorCode::StorageError, &message);
        }
    }
    if in_workspaces {
        (deps.notify_workspaces_changed)(&dirname(&target)).await?;
    }
    keep_tree_in_step(request.log(), deps.tree.apply_delete(&target).await);
    Ok(Payload::json(&StorageDeleteResponse { ok: true, freed_bytes }))
}

/// Same parent only (not a move), never onto an existing entry. Like /api/fs/rename the leaf stays literal (renaming a symlink renames the
/// link), a case-only rename of the same inode goes through, and sessions inside a renamed dir are left alone (their cwd follows the
/// inode).
async fn rename(deps: &StorageActionRouteDeps, request: &Request, reply: &Reply) -> Result<Payload> {
    let body = request.body();
    let path = valid_path(body.get("path").and_then(Value::as_str));
    let new_name = body.get("newName").and_then(Value::as_str).map(str16::trim).filter(|name| !name.is_empty());
    let (Some(path), Some(new_name)) = (path, new_name) else {
        return fail(reply, 400, StorageErrorCode::InvalidRequest, "path and newName required.");
    };
    if new_name.contains(['\\', '/']) || new_name == "." || new_name == ".." {
        return fail(reply, 400, StorageErrorCode::InvalidRequest, "newName must be a plain file or folder name.");
    }
    let (source, stats, actions) = match deps.guard.check(StorageAction::Rename, path).await? {
        StorageGuardCheck::Allowed { path, stats, actions } => (path, stats, actions),
        StorageGuardCheck::Refused { status, code, message } => return fail(reply, status, code, &message),
    };
    if new_name == basename(&source) {
        return Ok(Payload::json(&StorageRenameResponse { ok: true, path: source }));
    }
    let parent = dirname(&source);
    let target = join(&[&parent, new_name]);
    let kind = if stats.is_directory() { StorageNodeKind::Dir } else { StorageNodeKind::File };
    let target_actions = deps.guard.actions_for(&target, kind);
    if let Some(reason) = &target_actions.rename {
        return fail(reply, 403, StorageErrorCode::StorageForbidden, &format!("Can't rename it to \"{new_name}\": {reason}"));
    }
    // A rename must not turn something download refuses into something it allows.
    if let (Some(reason), None) = (&actions.download, &target_actions.download) {
        let message = format!("Can't rename it to \"{new_name}\": that would make it downloadable. {reason}");
        return fail(reply, 403, StorageErrorCode::StorageForbidden, &message);
    }
    if let Ok(existing) = fs::lstat(&target).await
        && !(existing.dev == stats.dev && existing.ino == stats.ino)
    {
        return fail(reply, 409, StorageErrorCode::StorageExists, &format!("A file or folder named \"{new_name}\" already exists."));
    }
    fs::rename(&source, &target).await?;
    (deps.notify_workspaces_changed)(&parent).await?;
    keep_tree_in_step(request.log(), deps.tree.apply_rename(&source, &target).await);
    Ok(Payload::json(&StorageRenameResponse { ok: true, path: target }))
}

/// Like /api/fs/download: a file streamed, a folder zipped on the fly (symlinks inside stored as links). Also accepts ?token= (the
/// onRequest hook) so a native `<a download>` works. The guard judges the real target, so a symlink (or a symlinked parent) into a secret
/// is refused.
async fn download(deps: &StorageActionRouteDeps, request: &Request, reply: &Reply) -> Result<Payload> {
    let path = fs_path_from_query(&request.query());
    let Some(path) = valid_path(path.as_deref()) else {
        return fail(reply, 400, StorageErrorCode::InvalidRequest, "An absolute path is required.");
    };
    let (target, stats) = match deps.guard.check(StorageAction::Download, path).await? {
        StorageGuardCheck::Allowed { path, stats, .. } => (path, stats),
        StorageGuardCheck::Refused { status, code, message } => return fail(reply, status, code, &message),
    };
    let name = basename(&target);
    if stats.is_file() {
        // Open without following a link and confirm the descriptor is the file the guard judged: a component swapped for a symlink since
        // then can't redirect the read.
        let handle = fs::open(&target, constants::O_RDONLY | constants::O_NOFOLLOW).await?;
        let sent = send_opened(request, reply, &handle, &target, &name).await;
        if sent.is_err() {
            let _ = handle.close().await;
        }
        return sent;
    }
    if stats.is_directory() {
        if !send_folder_zip(request, reply, &target, &name)? {
            return fail(reply, 501, StorageErrorCode::StorageUnsupported, "No zip tool (bsdtar/zip/7z) on the server PATH.");
        }
        return Ok(Payload::Undefined);
    }
    fail(reply, 400, StorageErrorCode::StorageError, "Not a file or folder.")
}

async fn send_opened(request: &Request, reply: &Reply, handle: &FileHandle, target: &str, name: &str) -> Result<Payload> {
    let opened = handle.stat().await?;
    if !opened.is_file() || fs::readlink(&format!("/proc/self/fd/{}", handle.fd())).await? != target {
        handle.close().await?;
        return fail(reply, 400, StorageErrorCode::StorageError, "The file changed while it was being opened.");
    }
    // The helper reads no more than `opened.size` bytes, and opens no stream for an empty file or a range past its end: the handle is
    // closed here then.
    let streamed = Cell::new(false);
    let sent = send_file_download(reply, request.header("range").as_deref(), name, opened.size, |range| {
        streamed.set(true);
        let options = ReadStreamOptions { start: Some(range.start), end: Some(range.end), ..ReadStreamOptions::default() };
        let stream = handle.create_read_stream(options);
        async move { Ok(stream) }
    })
    .await?;
    if !streamed.get() {
        handle.close().await?;
    }
    Ok(sent)
}

/// An absolute path without NUL bytes, or `None`.
fn valid_path(value: Option<&str>) -> Option<&str> {
    value.filter(|path| is_absolute(path) && !path.contains('\0'))
}

/// The entry is already gone/renamed on disk; a saved scan that failed to follow is stale until the next scan, not a failed action: so log
/// it, don't fail.
fn keep_tree_in_step<T>(log: &Logger, updated: Result<T>) -> Option<T> {
    updated.map_err(|error| log.warn_with(Fields::err(&error), "storage: the saved scan could not follow an action")).ok()
}

/// Gone means ENOENT/ENOTDIR; any other lstat error (an unreadable parent) counts as still there.
fn still_exists(path: &str) -> LocalBoxFuture<'static, bool> {
    let path = path.to_owned();
    Box::pin(async move { fs::lstat(&path).await.map_or_else(|error| !matches!(error.code(), Some("ENOENT" | "ENOTDIR")), |_| true) })
}

fn is_permission_error(error: &Error) -> bool {
    matches!(error.code(), Some("EACCES" | "EPERM"))
}

/// `rm -rf` of `path` through `sudo -n`, when the service user's sudoers rules allow exactly that command. `--one-file-system` keeps it off
/// anything mounted inside the tree, and it runs in the daemon's mount namespace, so what systemd mounts read-only for the service stays
/// read-only to it. The guard has already judged `path`.
async fn sudo_remove(path: &str) -> Result<RootRemoval> {
    if process::getuid() == 0 {
        return Ok(RootRemoval::Unavailable);
    }
    if run("sudo", &["-n", "-l", "rm", "-rf", "--one-file-system", "--", path]).await?.code != 0 {
        return Ok(RootRemoval::Unavailable);
    }
    let result = run("sudo", &["-n", "rm", "-rf", "--one-file-system", "--", path]).await?;
    if result.code == 0 {
        return Ok(RootRemoval::Removed);
    }
    let lines: Vec<&str> = str16::trim(&result.stderr).split('\n').filter(|line| !line.is_empty()).collect();
    let more = if lines.len() > 1 { format!(" (and {} more)", lines.len() - 1) } else { String::new() };
    let first = lines.first().map_or_else(|| format!("rm exited with {}", result.code), |line| (*line).to_owned());
    Ok(RootRemoval::Failed { message: format!("{first}{more}") })
}

#[derive(Clone)]
struct RunResult {
    code: i64,
    stderr: String,
}

/// Runs `command` without a shell; stderr is kept up to its first 16 KB.
async fn run(command: &str, args: &[&str]) -> Result<RunResult> {
    let mut env = process::env();
    env.insert("LC_ALL".to_owned(), "C".to_owned());
    let options =
        SpawnOptions { stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(), env: Some(env), ..SpawnOptions::default() };
    let child = process::spawn(command, args, options)?;
    let stderr: Rc<RefCell<String>> = Rc::default();
    let kept = stderr.clone();
    child.stderr().on_data(move |chunk| {
        let mut stderr = kept.borrow_mut();
        if str16::len(&stderr) < 16_384 {
            stderr.push_str(&String::from_utf8_lossy(chunk));
        }
    });
    let done = Deferred::new();
    let failed = done.clone();
    child.on_error(move |error| _ = failed.resolve(RunResult { code: -1, stderr: error.message().to_owned() }));
    let closed = done.clone();
    child.on_close(move |code, _| _ = closed.resolve(RunResult { code: code.unwrap_or(-1), stderr: stderr.borrow().clone() }));
    Ok(done.promise().await)
}

fn deleted_prefix(freed_bytes: i64) -> String {
    if freed_bytes > 0 { format!("Deleted {}, then stopped: ", format_bytes(freed_bytes)) } else { String::new() }
}

/// Why a delete stopped, and what it removed first. Removing an entry needs write access to the directory holding it, so a permission error
/// names that directory's owner when it isn't the service user (a root container's build output, say).
async fn partial_delete_message(error: &Error, freed_bytes: i64) -> String {
    let done = deleted_prefix(freed_bytes);
    let Some(path) = error.prop("path").and_then(Value::as_str).filter(|_| is_permission_error(error)) else {
        return format!("{done}{}", error.message());
    };
    let holder = dirname(path);
    let why = match fs::lstat(&holder).await {
        Ok(stats) if stats.uid != process::getuid() => {
            let owner = if stats.uid == 0 { "root".to_owned() } else { format!("user id {}", stats.uid) };
            format!(
                " {holder} belongs to {owner}, so the Orquester service user can't remove entries in it, and it has no passwordless sudo to do so as root."
            )
        }
        _ => String::new(),
    };
    format!("{done}permission denied removing {path}.{why} The rest is still on disk.")
}

fn fail(reply: &Reply, status: u16, code: StorageErrorCode, message: &str) -> Result<Payload> {
    reply.code(i64::from(status)).send(json!({ "code": code, "message": message }))
}

#[cfg(test)]
#[path = "action_routes_test.rs"]
mod action_routes_test;
