//! Uploaded files: the daemon-private store of terminal uploads (`<appdir>/daemon/uploads/<sessionId>`) and the placing of project ones.
#![allow(dead_code)] // until the bodies that call these land
use indexmap::IndexSet;
use orq_api_5::api_pkg::{FsEntry, FsEntryKind, FsListResponse};
use rt::fs::RmOptions;
use rt::path::{basename, dirname, join};
use rt::{Result, crypto, fs, intl, promise, sort, str16};

/// How often "rename" (keep both) looks for a free name when uploads race for each one it finds.
pub(super) const MAX_UPLOAD_RENAME_ATTEMPTS: usize = 100;

fn uploads_root_dir(daemon_dir: &str) -> String {
    join(&[daemon_dir, "uploads"])
}

/// `<daemon dir>/uploads/<session id>`.
pub(super) fn session_uploads_dir(daemon_dir: &str, session_id: &str) -> String {
    join(&[&uploads_root_dir(daemon_dir), session_id])
}

/// Whether a relayed chat upload's answer closes the connection: a refusal while body bytes remain on the socket. `complete` is the HTTP
/// parser's (`None`: an injected request, read as incomplete).
pub(super) fn relayed_upload_closes_connection(status: i64, complete: Option<bool>) -> bool {
    status >= 400 && complete != Some(true)
}

/// The final on-disk basename of an uploaded file, from the client's name hint and MIME type: a short random prefix and safe characters
/// only, so names never collide, need no shell quoting and cannot traverse.
pub(super) fn upload_file_name(raw_name: &str, mime: Option<&str>) -> String {
    let base = raw_name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut safe: String = base.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    if safe.is_empty() || safe == "." || safe == ".." {
        safe = match mime_extension(mime) {
            Some(ext) => format!("pasted.{ext}"),
            None => "pasted".to_owned(),
        };
    }
    format!("{}-{safe}", &crypto::random_uuid()[..8])
}

/// The extension of a clipboard image (or file) that carries no name.
fn mime_extension(mime: Option<&str>) -> Option<&'static str> {
    let essence = str16::trim(mime?.split(';').next().unwrap_or("")).to_lowercase();
    Some(match essence.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => return None,
    })
}

/// Drop one session's uploaded files (best-effort).
pub(super) async fn remove_session_uploads(daemon_dir: &str, session_id: &str) {
    let _ = fs::rm(&session_uploads_dir(daemon_dir, session_id), RmOptions::RECURSIVE_FORCE).await;
}

/// On boot, drop the uploads of every session that is not live (best-effort).
pub(super) async fn sweep_orphan_uploads(daemon_dir: &str, live_ids: &IndexSet<String>) {
    // An error: no uploads dir yet (or an unreadable one), nothing to sweep.
    let Ok(entries) = fs::readdir(&uploads_root_dir(daemon_dir)).await else { return };
    promise::all_settled(entries.into_iter().filter(|id| !live_ids.contains(id)).map(|id| {
        let daemon_dir = daemon_dir.to_owned();
        async move { remove_session_uploads(&daemon_dir, &id).await }
    }))
    .await;
}

/// Put the received upload `tmp` at `target` only while nothing is there: a hard link, or an exclusive create where links are not
/// supported. False when the name is taken (`tmp` is then left for the caller).
pub(super) async fn place_exclusive(tmp: &str, target: &str) -> Result<bool> {
    // A hard link fails EEXIST on any entry, a dangling symlink included, so a concurrent upload's file is never replaced. Where links are
    // not supported, an exclusive create claims the name before the rename.
    if let Err(error) = fs::link(tmp, target).await {
        match error.code() {
            Some("EEXIST") => return Ok(false),
            Some("EPERM" | "ENOTSUP" | "EOPNOTSUPP" | "ENOSYS") => {}
            _ => return Err(error),
        }
        let claimed = match fs::open(target, "wx").await {
            Ok(handle) => handle.close().await,
            Err(claim) => Err(claim),
        };
        if let Err(claim) = claimed {
            return if claim.code() == Some("EEXIST") { Ok(false) } else { Err(claim) };
        }
        fs::rename(tmp, target).await?;
        return Ok(true);
    }
    let _ = fs::unlink(tmp).await;
    Ok(true)
}

/// Whether a FILE (not a folder) sits where `segments` under `dir` need folders: an upload there cannot land.
pub(super) async fn file_on_folder_path(dir: &str, segments: &[String]) -> bool {
    let mut current = dir.to_owned();
    for segment in segments {
        current = join(&[&current, segment]);
        match fs::stat(&current).await {
            Ok(entry) if !entry.is_directory() => return true,
            Ok(_) => {}
            // Missing: made on the way. ENOTDIR: a file earlier on the path.
            Err(error) => return error.code() == Some("ENOTDIR"),
        }
    }
    false
}

/// The next free `name (n).ext` beside `desired` (n = 1, 2, …). A leading-dot name is kept whole.
pub(super) async fn next_available_name(desired: &str) -> String {
    let dir = dirname(desired);
    let base = basename(desired);
    let (stem, ext) = match base.rfind('.') {
        Some(dot) if dot > 0 => base.split_at(dot),
        _ => (base.as_str(), ""),
    };
    let mut n = 1_i64;
    loop {
        let candidate = join(&[&dir, &format!("{stem} ({n}){ext}")]);
        // No entry (a dangling link is one): free.
        if fs::lstat(&candidate).await.is_err() {
            return candidate;
        }
        n += 1;
    }
}

/// List a directory for the file browser (dirs first, dotfiles included).
pub(super) async fn list_files(path: &str) -> Result<FsListResponse> {
    let dirents = fs::readdir_types(path).await?;
    let mut entries: Vec<FsEntry> = promise::all_settled(dirents.into_iter().map(|dirent| {
        let full = join(&[path, &dirent.name]);
        async move {
            let kind = if dirent.is_directory() { FsEntryKind::Dir } else { FsEntryKind::File };
            let size = if kind == FsEntryKind::File { fs::stat(&full).await.map_or(0, |stats| stats.size) } else { 0 };
            FsEntry { name: dirent.name, path: full, kind, size }
        }
    }))
    .await;
    sort::sort_by(&mut entries, |a, b| {
        (a.kind != FsEntryKind::Dir).cmp(&(b.kind != FsEntryKind::Dir)).then_with(|| intl::locale_compare(&a.name, &b.name))
    });
    let parent = dirname(path);
    Ok(FsListResponse { path: path.to_owned(), parent: if parent == path { None } else { Some(parent) }, entries })
}
