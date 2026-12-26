//! Port of apps/daemon/src/boxes/sync/host-fs.ts
//!
//! Config sync, the host side: walking a config root the way a CLI reads it (symlinks followed, so links into the shared system config are
//! materialized as real files in the box, except a top-level dir link the caller chooses to mirror, see [`HostWalkOptions::mirror_link`]),
//! view hashes cached by (size, mtime), and atomic writes that go through symlinks to their targets (an approved change to
//! `<home>/skills/x` lands in the shared `~/.claude/skills`).
use super::codecs::{CodecContext, sync_codec};
use super::rules::{SYNC_TEMP_MARKER, SyncCodecId, SyncRule, is_denied_real_path, is_inside_path, is_safe_rel_path, is_synced_rel};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxPathMap;
use rt::stream::{Bytes, Readable};
use rt::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// Errors that mean a path is not there: gone, a file where a dir was expected, a link loop (a dangling link). Anything else (EACCES, EIO,
/// EMFILE…) says nothing about the path and must never be read as a deletion.
pub fn is_absent_error(error: &Error) -> bool {
    matches!(error.code(), Some("ENOENT" | "ENOTDIR" | "ELOOP"))
}

/// A host fs call's result, or `None` when the path is absent; any other failure stays one: `or_absent(rt::fs::lstat(path).await)?`.
pub fn or_absent<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if is_absent_error(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Files larger than this never sync (logged once per walk).
pub const MAX_SYNC_FILE_BYTES: i64 = 64 * 1024 * 1024;
/// A root with more files than this stops at the cap (logged).
pub const MAX_SYNC_FILES_PER_ROOT: usize = 20_000;
const MAX_DEPTH: usize = 24;

/// A host file of a walk.
#[derive(Clone, Debug, PartialEq)]
pub struct HostFile {
    /// The path as the CLI sees it (under the root, through any links).
    pub path: String,
    pub rel: String,
    /// Its realpath (where the bytes are, and where an approved change is written).
    pub real: String,
    pub size: i64,
    pub mtime_ms: f64,
    pub mode: i64,
}

/// A host directory a watcher must cover: `recursive` for linked dirs, the parent of a linked file otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostWatchTarget {
    pub dir: String,
    pub recursive: bool,
    /// For a parent-of-a-linked-file target: the one name in `dir` that matters.
    pub name: Option<String>,
    /// The logical path `dir` (or `dir/name`) stands for.
    pub logical: String,
}

/// What [`walk_host`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostTree {
    pub files: IndexMap<String, HostFile>,
    /// Logical dirs (included ones and everything below them).
    pub dirs: IndexSet<String>,
    pub watch: Vec<HostWatchTarget>,
    /// Paths skipped by the deny list or the size cap (never their content).
    pub skipped: Vec<String>,
    /// Paths whose state could not be read (permissions, I/O errors): nothing at or below them is known, so a pass neither pushes nor
    /// deletes there.
    pub unreadable: Vec<String>,
    /// Mirrored top-level links (see [`HostWalkOptions::mirror_link`]): entry name → the target's realpath. Not descended.
    pub links: IndexMap<String, String>,
}

/// `(name, real, root_real)`.
pub type MirrorLink = Rc<dyn Fn(&str, &str, &str) -> bool>;

/// Options of [`walk_host`].
#[derive(Clone, Default)]
pub struct HostWalkOptions {
    /// For an included top-level entry that is a symlink to a directory (its target already checked against the deny list): true = report it
    /// in [`HostTree::links`] instead of walking it. `root_real` is the root's realpath.
    pub mirror_link: Option<MirrorLink>,
}

/// Makes a host fs call of [`walk_host`] fail: `(operation, path)`, the operation being `lstat`, `stat`, `realpath` or `readdir`.
#[cfg(test)]
pub(crate) type HostFsFault = Rc<dyn Fn(&str, &str) -> Option<Error>>;
// TS tests mock `fsPromises.lstat`/`readdir`; the walk asks this first.
#[cfg(test)]
thread_local!(pub(crate) static HOST_FS_FAULT: RefCell<Option<HostFsFault>> = const { RefCell::new(None) });

/// `path` below `root`, relative to it; `None` for the root itself and for anything outside.
pub fn rel_of<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if !is_inside_path(path, root) || path == root {
        return None;
    }
    path.get(if root.ends_with('/') { root.len() } else { root.len() + 1 }..)
}

/// Walk `root` under `rule`: only included top-level entries, excluded names skipped, the deny list checked on the logical path and on every
/// realpath. A symlink cycle (a dir whose realpath is already an ancestor's) is not entered. Only a path that is not there counts as absent:
/// one whose state cannot be read lands in [`HostTree::unreadable`].
pub async fn walk_host(root: &str, rule: &SyncRule, deny_roots: &[String], options: HostWalkOptions) -> HostTree {
    todo!()
}

/// One logical path, as [`walk_host`] would report it (`None` = absent, excluded, denied or not a file). A path whose state cannot be read
/// fails: it is never "absent".
pub async fn host_file_at(root: &str, rule: &SyncRule, path: &str, deny_roots: &[String]) -> Result<Option<HostFile>> {
    todo!()
}

/// SHA-256 hex of the bytes (of a string: its UTF-8).
pub fn sha256(data: impl AsRef<[u8]>) -> String {
    rt::crypto::sha256_hex(data)
}

/// SHA-256 hex of a whole host file.
pub async fn sha256_file(path: &str) -> Result<String> {
    todo!()
}

/// A codec context's cache key part (the claude-json view depends on the box's path map).
pub fn path_map_key(paths: &BoxPathMap) -> String {
    match paths {
        BoxPathMap::Identity => "identity".to_owned(),
        BoxPathMap::WindowsPrefix { prefix } => format!("win:{prefix}"),
    }
}

struct CachedHash {
    size: i64,
    mtime_ms: f64,
    hash: Option<String>,
}

/// View hashes of host files, keyed by (realpath, codec, path map) and reused while the file's size and mtime stay the same. `None` = the
/// file cannot be synced (a config that does not parse).
pub struct HostViewHashes {
    max_entries: usize,
    cache: RefCell<IndexMap<String, CachedHash>>,
}
impl Default for HostViewHashes {
    fn default() -> Self {
        Self::new()
    }
}
impl HostViewHashes {
    /// Room for 50 000 files.
    pub fn new() -> Self {
        Self::with_max_entries(50_000)
    }
    /// The oldest entry goes once `max_entries` are kept.
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self { max_entries, cache: RefCell::default() }
    }
    /// The hash of the file's host view.
    pub async fn hash(&self, file: &HostFile, rule: &SyncRule, ctx: &CodecContext) -> Result<Option<String>> {
        todo!()
    }
}

/// Where a write to logical `path` lands: the realpath of the file when it exists, else the realpath of its nearest existing ancestor plus
/// the rest.
pub async fn host_write_target(path: &str) -> String {
    todo!()
}

/// Write `data` to `target` (a real path) through a sibling temp file and a rename.
pub async fn write_host_file_atomic(target: &str, data: Bytes, mode: i64) -> Result<()> {
    todo!()
}

/// What [`write_host_stream_atomic`] writes: a stream, or chunks already here.
pub enum HostWriteSource {
    Stream(Readable),
    Chunks(Vec<Bytes>),
}
impl From<Readable> for HostWriteSource {
    fn from(stream: Readable) -> Self {
        Self::Stream(stream)
    }
}
impl From<Vec<Bytes>> for HostWriteSource {
    fn from(chunks: Vec<Bytes>) -> Self {
        Self::Chunks(chunks)
    }
}

/// What was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostWritten {
    pub bytes: i64,
    pub sha256: String,
}

/// Options of [`write_host_stream_atomic`].
pub struct HostWriteOptions<'a> {
    pub max_bytes: i64,
    /// Sees what was written and may refuse it: its answer is the error message.
    pub check: Option<&'a dyn Fn(&HostWritten) -> Option<String>>,
}

/// Stream `source` into `target` (its dir must exist) through a sibling temp file and a rename, hashing on the host as the bytes pass. More
/// than `max_bytes` aborts; `check` runs before the rename, so a refused or failed write leaves `target` as it was.
pub async fn write_host_stream_atomic(target: &str, source: HostWriteSource, mode: i64, options: HostWriteOptions<'_>) -> Result<HostWritten> {
    todo!()
}

/// The host file `rel` names below `base`, for a write that must stay there (transcripts mirrored from a box): `rel` must be plain names
/// only, missing dirs are created (0700), and no symlink below `base` is followed: a link (or anything but a dir) where a dir is expected, or
/// anything but a regular file at the target, is refused. The answer is under `realpath(base)`, so the file it names is inside `base`'s
/// realpath by construction.
pub async fn host_target_below(base: &str, rel: &str) -> Result<String> {
    todo!()
}
