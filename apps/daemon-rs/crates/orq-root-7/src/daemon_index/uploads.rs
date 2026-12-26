//! Uploaded files: the daemon-private store of terminal uploads (`<appdir>/daemon/uploads/<sessionId>`) and the placing of project ones.
#![allow(dead_code)] // until the bodies that call these land
use indexmap::IndexSet;
use orq_api_5::api_pkg::FsListResponse;
use rt::Result;

/// How often "rename" (keep both) looks for a free name when uploads race for each one it finds.
pub(super) const MAX_UPLOAD_RENAME_ATTEMPTS: usize = 100;

/// `<daemon dir>/uploads/<session id>`.
pub(super) fn session_uploads_dir(daemon_dir: &str, session_id: &str) -> String {
    rt::path::join(&[daemon_dir, "uploads", session_id])
}

/// Whether a relayed chat upload's answer closes the connection: a refusal while body bytes remain on the socket. `complete` is the HTTP
/// parser's (`None`: an injected request, read as incomplete).
pub(super) fn relayed_upload_closes_connection(status: i64, complete: Option<bool>) -> bool {
    status >= 400 && complete != Some(true)
}

/// The final on-disk basename of an uploaded file, from the client's name hint and MIME type: a short random prefix and safe characters
/// only, so names never collide, need no shell quoting and cannot traverse.
pub(super) fn upload_file_name(raw_name: &str, mime: Option<&str>) -> String {
    let _ = (raw_name, mime);
    todo!()
}

/// Drop one session's uploaded files (best-effort).
pub(super) async fn remove_session_uploads(daemon_dir: &str, session_id: &str) {
    let _ = (daemon_dir, session_id);
    todo!()
}

/// On boot, drop the uploads of every session that is not live (best-effort).
pub(super) async fn sweep_orphan_uploads(daemon_dir: &str, live_ids: &IndexSet<String>) {
    let _ = (daemon_dir, live_ids);
    todo!()
}

/// Put the received upload `tmp` at `target` only while nothing is there: a hard link, or an exclusive create where links are not
/// supported. False when the name is taken (`tmp` is then left for the caller).
pub(super) async fn place_exclusive(tmp: &str, target: &str) -> Result<bool> {
    let _ = (tmp, target);
    todo!()
}

/// Whether a FILE (not a folder) sits where `segments` under `dir` need folders: an upload there cannot land.
pub(super) async fn file_on_folder_path(dir: &str, segments: &[String]) -> bool {
    let _ = (dir, segments);
    todo!()
}

/// The next free `name (n).ext` beside `desired` (n = 1, 2, …). A leading-dot name is kept whole.
pub(super) async fn next_available_name(desired: &str) -> String {
    let _ = desired;
    todo!()
}

/// List a directory for the file browser (dirs first, dotfiles included).
pub(super) async fn list_files(path: &str) -> Result<FsListResponse> {
    let _ = path;
    todo!()
}
