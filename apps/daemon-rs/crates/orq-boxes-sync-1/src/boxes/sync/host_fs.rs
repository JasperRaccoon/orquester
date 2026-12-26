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
use rt::fs::constants::{O_CREAT, O_EXCL, O_NOFOLLOW, O_WRONLY};
use rt::fs::{FileHandle, MkdirOptions, ReadStreamOptions, RmOptions, Stats};
use rt::path::posix::{self, basename, dirname};
use rt::stream::{Bytes, Readable};
use rt::{Error, LocalBoxFuture, Result};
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

#[cfg(test)]
fn fault(operation: &str, path: &str) -> Result<()> {
    let fault = HOST_FS_FAULT.with_borrow(Clone::clone);
    fault.and_then(|fault| fault(operation, path)).map_or(Ok(()), Err)
}
#[cfg(not(test))]
fn fault(_operation: &str, _path: &str) -> Result<()> {
    Ok(())
}

async fn lstat(path: &str) -> Result<Stats> {
    fault("lstat", path)?;
    rt::fs::lstat(path).await
}
async fn stat(path: &str) -> Result<Stats> {
    fault("stat", path)?;
    rt::fs::stat(path).await
}
async fn realpath(path: &str) -> Result<String> {
    fault("realpath", path)?;
    rt::fs::realpath(path).await
}
async fn readdir(path: &str) -> Result<Vec<String>> {
    fault("readdir", path)?;
    rt::fs::readdir(path).await
}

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
    let mut walk = HostWalk { rule, deny_roots, options, root_real: String::new(), tree: HostTree::default() };
    let Some(Some(root_real)) = walk.read(root, realpath(root).await) else { return walk.tree };
    walk.tree.watch.push(HostWatchTarget { dir: root_real.clone(), recursive: true, name: None, logical: root.to_owned() });
    walk.root_real = root_real.clone();
    let Some(Some(mut names)) = walk.read(root, readdir(root).await) else { return walk.tree };
    rt::sort::sort(&mut names);
    let ancestors = [root_real];
    for name in names {
        if rule.include.contains(&name) {
            walk.visit(format!("{root}/{name}"), name, 1, &ancestors).await;
        }
    }
    walk.tree
}

/// A [`walk_host`] under way.
struct HostWalk<'a> {
    rule: &'a SyncRule,
    deny_roots: &'a [String],
    options: HostWalkOptions,
    root_real: String,
    tree: HostTree,
}
impl HostWalk<'_> {
    /// The operation's result; `Some(None)` when absent; `None` (and `path` recorded) when unreadable.
    fn read<T>(&mut self, path: &str, result: Result<T>) -> Option<Option<T>> {
        let state = or_absent(result).ok();
        if state.is_none() {
            self.tree.unreadable.push(path.to_owned());
        }
        state
    }

    fn visit<'b>(&'b mut self, path: String, rel: String, depth: usize, ancestors: &'b [String]) -> LocalBoxFuture<'b, ()> {
        Box::pin(async move {
            if self.tree.files.len() >= MAX_SYNC_FILES_PER_ROOT || depth > MAX_DEPTH {
                return;
            }
            if !is_synced_rel(self.rule, &rel) {
                if self.rule.include.contains(rel.split('/').next().unwrap_or_default()) && !self.rule.excluded(&rel) {
                    self.tree.skipped.push(path);
                }
                return;
            }
            let Some(Some(link)) = self.read(&path, lstat(&path).await) else { return };
            let Some(info) = self.read(&path, stat(&path).await) else { return };
            let Some(real) = self.read(&path, realpath(&path).await) else { return };
            let (Some(info), Some(real)) = (info, real) else { return }; // dangling link
            if is_denied_real_path(&real, self.deny_roots) || real.contains(SYNC_TEMP_MARKER) {
                self.tree.skipped.push(path);
                return;
            }
            if info.is_directory() {
                if ancestors.contains(&real) {
                    return;
                }
                if depth == 1
                    && link.is_symbolic_link()
                    && self.options.mirror_link.clone().is_some_and(|mirror_link| mirror_link(&rel, &real, &self.root_real))
                {
                    self.tree.links.insert(rel, real);
                    return;
                }
                // Unreadable, or gone meanwhile.
                let Some(Some(mut names)) = self.read(&path, readdir(&path).await) else { return };
                self.tree.dirs.insert(path.clone());
                if link.is_symbolic_link() {
                    self.tree.watch.push(HostWatchTarget { dir: real.clone(), recursive: true, name: None, logical: path.clone() });
                }
                let next: Vec<String> = ancestors.iter().cloned().chain([real]).collect();
                rt::sort::sort(&mut names);
                for name in names {
                    self.visit(format!("{path}/{name}"), format!("{rel}/{name}"), depth + 1, &next).await;
                }
                return;
            }
            if !info.is_file() {
                return;
            }
            if info.size > MAX_SYNC_FILE_BYTES {
                self.tree.skipped.push(path);
                return;
            }
            if link.is_symbolic_link() {
                let target = HostWatchTarget { dir: dirname(&real), recursive: false, name: Some(basename(&real)), logical: path.clone() };
                self.tree.watch.push(target);
            }
            self.tree.files.insert(path.clone(), host_file(path, rel, real, &info));
        })
    }
}

fn host_file(path: String, rel: String, real: String, info: &Stats) -> HostFile {
    HostFile { path, rel, real, size: info.size, mtime_ms: info.mtime_ms(), mode: info.mode & 0o777 }
}

/// One logical path, as [`walk_host`] would report it (`None` = absent, excluded, denied or not a file). A path whose state cannot be read
/// fails: it is never "absent".
pub async fn host_file_at(root: &str, rule: &SyncRule, path: &str, deny_roots: &[String]) -> Result<Option<HostFile>> {
    let Some(rel) = rel_of(root, path).filter(|rel| is_synced_rel(rule, rel)) else { return Ok(None) };
    let Some(info) = or_absent(stat(path).await)?.filter(|info| info.is_file() && info.size <= MAX_SYNC_FILE_BYTES) else {
        return Ok(None);
    };
    let Some(real) = or_absent(realpath(path).await)?.filter(|real| !is_denied_real_path(real, deny_roots)) else { return Ok(None) };
    Ok(Some(host_file(path.to_owned(), rel.to_owned(), real, &info)))
}

/// SHA-256 hex of the bytes (of a string: its UTF-8).
pub fn sha256(data: impl AsRef<[u8]>) -> String {
    rt::crypto::sha256_hex(data)
}

/// SHA-256 hex of a whole host file.
pub async fn sha256_file(path: &str) -> Result<String> {
    let mut hash = rt::crypto::sha256();
    let stream = rt::fs::create_read_stream(path, ReadStreamOptions::default());
    let mut chunks = stream.iter();
    while let Some(chunk) = chunks.next().await {
        hash.push(chunk?);
    }
    Ok(hash.digest_hex())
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
        let codec_id = rule.codec(&file.rel);
        let key = format!("{codec_id}|{}|{}", path_map_key(&ctx.paths), file.real);
        if let Some(cached) = self.cache.borrow().get(&key)
            && cached.size == file.size
            && cached.mtime_ms == file.mtime_ms
        {
            return Ok(cached.hash.clone());
        }
        let hash = if codec_id == SyncCodecId::Raw {
            Some(sha256_file(&file.real).await?)
        } else {
            sync_codec(codec_id).host_view(&rt::fs::read_file(&file.real).await?.into(), ctx)?.map(sha256)
        };
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= self.max_entries {
            cache.shift_remove_index(0);
        }
        cache.insert(key, CachedHash { size: file.size, mtime_ms: file.mtime_ms, hash: hash.clone() });
        Ok(hash)
    }
}

/// Where a write to logical `path` lands: the realpath of the file when it exists, else the realpath of its nearest existing ancestor plus
/// the rest.
pub async fn host_write_target(path: &str) -> String {
    if let Ok(existing) = realpath(path).await {
        return existing;
    }
    let mut missing = Vec::new();
    let mut dir = path.to_owned();
    loop {
        missing.insert(0, basename(&dir));
        dir = dirname(&dir);
        if let Ok(real) = realpath(&dir).await {
            let parts: Vec<&str> = [real.as_str()].into_iter().chain(missing.iter().map(String::as_str)).collect();
            return posix::join(&parts);
        }
        if dir == "/" || dir == "." {
            return path.to_owned();
        }
    }
}

/// Opens a new temp file: never through a link, never an existing file.
const NEW_TEMP_FLAGS: i64 = O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW;

/// Write `data` to `target` (a real path) through a sibling temp file and a rename.
pub async fn write_host_file_atomic(target: &str, data: Bytes, mode: i64) -> Result<()> {
    rt::fs::mkdir(&dirname(target), MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let options = HostWriteOptions { max_bytes: data.len() as i64, check: None };
    write_host_stream_atomic(target, vec![data].into(), mode, options).await?;
    Ok(())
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
    let tmp = format!("{target}{SYNC_TEMP_MARKER}{}", rt::crypto::random_uuid());
    let written = async {
        let handle = rt::fs::open_with_mode(&tmp, NEW_TEMP_FLAGS, mode).await?;
        let copied = write_temp(&handle, source, options.max_bytes).await;
        handle.close().await?;
        let written = copied?;
        if let Some(refused) = options.check.and_then(|check| check(&written)) {
            return Err(Error::new(refused));
        }
        let _ = rt::fs::chmod(&tmp, mode).await;
        rt::fs::rename(&tmp, target).await?;
        Ok(written)
    }
    .await;
    if written.is_err() {
        let _ = rt::fs::rm(&tmp, RmOptions::FORCE).await;
    }
    written
}

async fn write_temp(handle: &FileHandle, source: HostWriteSource, max_bytes: i64) -> Result<HostWritten> {
    let mut hash = rt::crypto::sha256();
    let mut bytes = 0;
    let mut stream = None;
    let mut chunks = Vec::new().into_iter();
    match source {
        HostWriteSource::Stream(readable) => stream = Some(readable.iter()),
        HostWriteSource::Chunks(ready) => chunks = ready.into_iter(),
    }
    loop {
        let next = match &mut stream {
            Some(stream) => stream.next().await.transpose()?,
            None => chunks.next(),
        };
        let Some(chunk) = next else { break };
        bytes += chunk.len() as i64;
        if bytes > max_bytes {
            return Err(Error::new(format!("more than {max_bytes} bytes")));
        }
        hash.push(&chunk);
        handle.write(&chunk, None).await?;
    }
    handle.sync().await?;
    Ok(HostWritten { bytes, sha256: hash.digest_hex() })
}

/// The host file `rel` names below `base`, for a write that must stay there (transcripts mirrored from a box): `rel` must be plain names
/// only, missing dirs are created (0700), and no symlink below `base` is followed: a link (or anything but a dir) where a dir is expected, or
/// anything but a regular file at the target, is refused. The answer is under `realpath(base)`, so the file it names is inside `base`'s
/// realpath by construction.
pub async fn host_target_below(base: &str, rel: &str) -> Result<String> {
    if !is_safe_rel_path(rel) {
        return Err(Error::new(format!("not a plain relative path: {}", rt::json::quote(rel))));
    }
    rt::fs::mkdir(base, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let base_real = realpath(base).await?;
    let mut dir = if base_real == "/" { String::new() } else { base_real };
    let (dirs, name) = rel.rsplit_once('/').map_or((None, rel), |(dirs, name)| (Some(dirs), name));
    for segment in dirs.into_iter().flat_map(|dirs| dirs.split('/')) {
        let next = format!("{dir}/{segment}");
        let info = match or_absent(lstat(&next).await)? {
            Some(info) => info,
            None => {
                match rt::fs::mkdir(&next, MkdirOptions::new().mode(0o700)).await {
                    Err(error) if error.code() != Some("EEXIST") => return Err(error),
                    _ => {}
                }
                lstat(&next).await?
            }
        };
        if !info.is_directory() {
            return Err(Error::new(format!("{next} is not a plain directory")));
        }
        dir = next;
    }
    let target = format!("{dir}/{name}");
    if or_absent(lstat(&target).await)?.is_some_and(|info| !info.is_file()) {
        return Err(Error::new(format!("{target} is not a plain file")));
    }
    Ok(target)
}
