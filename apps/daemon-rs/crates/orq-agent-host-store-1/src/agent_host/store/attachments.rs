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

use rt::regex::Regex;
use rt::{path, str16};

const ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS: i64 = 80;

/// `(threadSegment)-(uuid)[-(ext)]`.
fn attachment_id_pattern() -> &'static Regex {
    rt::re!(
        r"^([a-z0-9_]+(?:-[a-z0-9_]+)*)-([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:-([a-z0-9]{1,10}))?$",
        "i"
    )
}

/// Extensions an attachment file may carry on disk.
const ATTACHMENT_FILENAME_EXTENSIONS: [&str; 6] = [".gif", ".jpg", ".jpeg", ".png", ".webp", ".bin"];

/// The reserved segment for an upload made before its thread exists (§5.1).
pub const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";
/// A `pending`-segment upload is swept after this long (§5.1).
pub const PENDING_ATTACHMENT_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// A `.part` file left by an interrupted upload is swept after this long.
pub const PARTIAL_UPLOAD_MAX_AGE_MS: i64 = 60 * 60 * 1000;

/// Normalise a path fragment that must stay inside the attachments dir. `None` for anything absolute, escaping or NUL-bearing.
fn normalize_attachment_relative_path(raw_relative_path: &str) -> Option<String> {
    let normalized = path::normalize(raw_relative_path);
    let normalized = normalized.trim_start_matches(['/', '\\']);
    if normalized.is_empty() || normalized.starts_with("..") || normalized.contains('\0') {
        return None;
    }
    Some(normalized.replace('\\', "/"))
}

/// The `[a-z0-9_-]` segment an id carries, or `None` when nothing is left of the thread id. `pending` is reserved, so a thread that sanitises
/// to it is stored as `_pending` instead.
pub fn to_safe_thread_attachment_segment(thread_id: &str) -> Option<String> {
    let segment = str16::trim(thread_id).to_lowercase();
    let segment = rt::re!(r"[^a-z0-9_-]+", "gi").replace(&segment, "-");
    let segment = rt::re!(r"-+", "g").replace(&segment, "-");
    let segment = rt::re!(r"^[-_]+|[-_]+$", "g").replace(&segment, "");
    let segment = str16::slice(&segment, 0, ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS);
    let segment = segment.trim_end_matches(['-', '_']);
    if segment.is_empty() {
        return None;
    }
    Some(if segment == PENDING_ATTACHMENT_THREAD_SEGMENT { "_pending" } else { segment }.to_owned())
}

/// The on-disk extension for a stored file, dot included; `.bin` for one it cannot use. `.part` is reserved for in-flight uploads: a stored
/// `archive.part` would look stale to the sweep and be deleted.
pub fn attachment_file_extension(file_name: &str) -> String {
    let extension = path::extname(file_name).to_lowercase();
    if extension == ".part" || !rt::re!(r"^\.[a-z0-9]{1,10}$").test(&extension) {
        return ".bin".to_owned();
    }
    extension
}

fn attachment_id_extension_suffix(extension: Option<&str>) -> String {
    let Some(extension) = extension.filter(|extension| !extension.is_empty()) else { return String::new() };
    let normalized = extension.strip_prefix('.').unwrap_or(extension).to_lowercase();
    if rt::re!(r"^[a-z0-9]{1,10}$").test(&normalized) { format!("-{normalized}") } else { "-bin".to_owned() }
}

/// Mint an id owned by `thread_id`. `None` when the thread id sanitises to nothing.
pub fn create_attachment_id(thread_id: &str, uuid: &str, extension: Option<&str>) -> Option<String> {
    let thread_segment = to_safe_thread_attachment_segment(thread_id)?;
    Some(format!("{thread_segment}-{uuid}{}", attachment_id_extension_suffix(extension)))
}

/// What an attachment id is made of, as spelled in it.
struct AttachmentIdParts {
    thread_segment: String,
    uuid: String,
    file_extension: Option<String>,
}

fn match_attachment_id(attachment_id: &str) -> Option<AttachmentIdParts> {
    let normalized_id = normalize_attachment_relative_path(attachment_id)?;
    if normalized_id.contains('/') || normalized_id.contains('.') {
        return None;
    }
    let found = attachment_id_pattern().exec(&normalized_id)?;
    Some(AttachmentIdParts {
        thread_segment: found.str(1).to_owned(),
        uuid: found.str(2).to_owned(),
        file_extension: found.get(3).map(str::to_owned),
    })
}

/// The thread segment an id names, lower case, or `None` when it is not an id.
pub fn parse_thread_segment_from_attachment_id(attachment_id: &str) -> Option<String> {
    match_attachment_id(attachment_id).map(|id| id.thread_segment.to_lowercase())
}

/// The extension an id carries, lower case and without its dot, or `None`.
pub fn parse_attachment_file_extension(attachment_id: &str) -> Option<String> {
    match_attachment_id(attachment_id)?.file_extension.map(|extension| extension.to_lowercase())
}

/// The file name a newly stored id is written under.
pub fn attachment_file_name(attachment_id: &str) -> String {
    match match_attachment_id(attachment_id) {
        Some(AttachmentIdParts { thread_segment, uuid, file_extension: Some(extension) }) => {
            format!("{thread_segment}-{uuid}.{}", extension.to_lowercase())
        }
        _ => format!("{attachment_id}.bin"),
    }
}

/// The id encoded in a stored file name, or `None` when the name is not one.
pub fn parse_attachment_id_from_relative_path(relative_path: &str) -> Option<String> {
    let normalized = normalize_attachment_relative_path(relative_path)?;
    if normalized.contains('/') {
        return None;
    }
    let (base, extension) = normalized.rsplit_once('.')?;
    if base.is_empty() || base.contains('.') {
        return None;
    }
    // `<thread>-<uuid>.<ext>` is the id `<thread>-<uuid>-<ext>`; a legacy `<id>.<ext>` name already carries its extension suffix in the base.
    if attachment_id_pattern().exec(base).is_some_and(|found| found.get(3).is_none()) {
        let id = format!("{base}-{}", extension.to_lowercase());
        if attachment_id_pattern().test(&id) {
            return Some(id);
        }
    }
    Some(base.to_owned())
}

/// Every candidate file name an id could be stored under, most specific first. An id with an extension suffix is stored as
/// [`attachment_file_name`], or as `<id>.<ext>` by earlier versions; ids without one are probed against the known extensions.
pub fn attachment_file_name_candidates(attachment_id: &str) -> Vec<String> {
    let Some(normalized_id) = normalize_attachment_relative_path(attachment_id).filter(|id| !id.contains(['/', '.'])) else {
        return Vec::new();
    };
    if let Some(extension) = parse_attachment_file_extension(&normalized_id) {
        return vec![attachment_file_name(&normalized_id), format!("{normalized_id}.{extension}")];
    }
    ATTACHMENT_FILENAME_EXTENSIONS.iter().map(|extension| format!("{normalized_id}{extension}")).collect()
}

#[cfg(test)]
#[path = "attachments_test.rs"]
mod attachments_test;
