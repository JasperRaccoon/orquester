//! Port of apps/daemon/src/agent-host/store/attachments.ts
//!
//! Attachment ids and paths (spec §5.1, §6.3).
//!
//! Bytes live under `<thread>/attachments/`, never in an event and never inline on the wire. An id is `<threadSegment>-<uuid>[-<ext>]` with
//! the thread segment sanitised to `[a-z0-9_-]`, so an id NAMES its owning thread and a traversal-shaped name cannot survive: every lookup
//! re-derives the directory from the thread id and refuses an id whose segment does not match.
//!
//! The id `<threadSegment>-<uuid>-<ext>` is stored as `<threadSegment>-<uuid>.<ext>`, the path an agent is handed in its prompt, so the
//! extension is not doubled. Files written as `<id>.<ext>` (`…-txt.txt`) by earlier versions still resolve and still map back to their id.

/// The reserved segment for an upload made before its thread exists (§5.1).
pub const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";
/// A `pending`-segment upload is swept after this long (§5.1).
pub const PENDING_ATTACHMENT_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// A `.part` file left by an interrupted upload is swept after this long.
pub const PARTIAL_UPLOAD_MAX_AGE_MS: i64 = 60 * 60 * 1000;

/// The `[a-z0-9_-]` segment an id carries, or `None` when nothing is left of the thread id. `pending` is reserved, so a thread that sanitises
/// to it is stored as `_pending` instead.
pub fn to_safe_thread_attachment_segment(thread_id: &str) -> Option<String> {
    let _ = thread_id;
    todo!()
}

/// The on-disk extension for a stored file, dot included; `.bin` for one it cannot use. `.part` is reserved for in-flight uploads: a stored
/// `archive.part` would look stale to the sweep and be deleted.
pub fn attachment_file_extension(file_name: &str) -> String {
    let _ = file_name;
    todo!()
}

/// Mint an id owned by `thread_id`. `None` when the thread id sanitises to nothing.
pub fn create_attachment_id(thread_id: &str, uuid: &str, extension: Option<&str>) -> Option<String> {
    let _ = (thread_id, uuid, extension);
    todo!()
}

/// The thread segment an id names, lower case, or `None` when it is not an id.
pub fn parse_thread_segment_from_attachment_id(attachment_id: &str) -> Option<String> {
    let _ = attachment_id;
    todo!()
}

/// The extension an id carries, lower case and without its dot, or `None`.
pub fn parse_attachment_file_extension(attachment_id: &str) -> Option<String> {
    let _ = attachment_id;
    todo!()
}

/// The file name a newly stored id is written under.
pub fn attachment_file_name(attachment_id: &str) -> String {
    let _ = attachment_id;
    todo!()
}

/// The id encoded in a stored file name, or `None` when the name is not one.
pub fn parse_attachment_id_from_relative_path(relative_path: &str) -> Option<String> {
    let _ = relative_path;
    todo!()
}

/// Every candidate file name an id could be stored under, most specific first. An id with an extension suffix is stored as
/// [`attachment_file_name`], or as `<id>.<ext>` by earlier versions; ids without one are probed against the known extensions.
pub fn attachment_file_name_candidates(attachment_id: &str) -> Vec<String> {
    let _ = attachment_id;
    todo!()
}
