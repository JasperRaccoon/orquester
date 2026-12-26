//! Port of apps/daemon/src/agent-profile/import/zip.ts
//!
//! Agent profile imports: extracting an uploaded `.zip` (spec §6) with `zip_js` (yauzl), refusing the whole archive on any entry that
//! could land outside the destination or is not a plain file or directory:
//!
//! - absolute paths, drive letters, `..` segments, NUL (yauzl's own `validateFileName` runs first; backslashes are read as `/`);
//! - symlinks (unix mode `0o120000` in the external attributes), encrypted entries;
//! - more than `max_entries` entries, or more than `max_bytes` uncompressed: counted from the declared sizes AND from the bytes
//!   actually inflated, so a lying header is caught too.
//!
//! Files are created with `wx` (never overwriting, never through a link: the tree holds none) and mode 0644, or 0755 when the entry was
//! executable. `__MACOSX/` resource-fork entries are skipped. On a refusal the caller removes the destination.

/// [`extract_zip`]'s limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipLimits {
    pub max_entries: i64,
    pub max_bytes: i64,
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;

/// Extracts `file` into the existing, empty directory `dest`. Refusals are `AgentProfileError`s (400 `IMPORT_FAILED`). Also run on the
/// knowledge transfer's worker thread: it uses nothing of the daemon's shared state.
pub async fn extract_zip(file: &str, dest: &str, limits: ZipLimits) -> rt::Result<()> {
    todo!()
}
