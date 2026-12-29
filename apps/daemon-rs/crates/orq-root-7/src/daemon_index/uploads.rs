//! Uploaded files: the daemon-private store of terminal uploads (`<appdir>/daemon/uploads/<sessionId>`) and the placing of project ones.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{FsEntry, FsEntryKind, FsListResponse};
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use rt::fs::RmOptions;
use rt::path::{dirname, extname, join};
use rt::{Result, crypto, fs, intl, promise, sort, str16};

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

/// The longest name kept of an upload: 255 bytes, the limit of the usual filesystems, less the `xxxxxxxx-` prefix.
const MAX_UPLOAD_NAME_LENGTH: usize = 255 - 9;

/// The final on-disk basename of an uploaded file, from the client's name hint and MIME type: a short random prefix and safe characters
/// only, so names never collide, need no shell quoting and cannot traverse. A name too long for the disk is cut before its extension.
pub(super) fn upload_file_name(raw_name: &str, mime: Option<&str>) -> String {
    let base = raw_name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut safe: String = base.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    if safe.is_empty() || safe == "." || safe == ".." {
        safe = match mime_extension(mime) {
            Some(ext) => format!("pasted.{ext}"),
            None => "pasted".to_owned(),
        };
    }
    if safe.len() > MAX_UPLOAD_NAME_LENGTH {
        // Cut before the extension, unless what follows the last dot is no extension. The name is ASCII.
        let ext = extname(&safe);
        let kept = if ext.len() <= 32 { ext.as_str() } else { "" };
        safe = format!("{}{kept}", &safe[..MAX_UPLOAD_NAME_LENGTH - kept.len()]);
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

/// List the directory `safe` (checked) for the file browser (dirs first, dotfiles included). A link to a directory inside `fs_root` is a
/// folder; any other link is a file. Paths are spelled under `path`, the caller's own spelling: a link that leads back to a folder above it
/// then gets a new path at every level, so a client's tree of open folders stays finite.
pub(super) async fn list_files(fs_root: &str, safe: &str, path: &str) -> Result<FsListResponse> {
    let dirents = fs::readdir_types(safe).await?;
    let mut entries: Vec<FsEntry> = promise::all_settled(dirents.into_iter().map(|dirent| {
        let (listed, full, fs_root) = (join(&[path, &dirent.name]), join(&[safe, &dirent.name]), fs_root.to_owned());
        async move {
            let info = if dirent.is_directory() { None } else { fs::stat(&full).await.ok() };
            let linked = info.as_ref().is_some_and(|info| info.is_directory()) && assert_inside_fs_root(&fs_root, &full).await.is_ok();
            let (kind, size) = match info {
                _ if linked || dirent.is_directory() => (FsEntryKind::Dir, 0),
                info => (FsEntryKind::File, info.map_or(0, |info| info.size)),
            };
            let link = dirent.is_symbolic_link().then_some(true);
            FsEntry { name: dirent.name, path: listed, kind, size, link }
        }
    }))
    .await;
    sort::sort_by(&mut entries, |a, b| {
        (a.kind != FsEntryKind::Dir).cmp(&(b.kind != FsEntryKind::Dir)).then_with(|| intl::locale_compare(&a.name, &b.name))
    });
    let parent = dirname(path);
    Ok(FsListResponse { path: path.to_owned(), parent: if parent == path { None } else { Some(parent) }, entries })
}
