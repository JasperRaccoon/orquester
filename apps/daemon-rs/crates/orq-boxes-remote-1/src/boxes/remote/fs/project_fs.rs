//! Port of apps/daemon/src/boxes/remote/fs/project-fs.ts
//!
//! [`ProjectFs`]: the file operations every file feature needs, against the place a project's files live (spec §8.7).
//! [`HostProjectFs`] is `rt::fs` on this machine; [`BoxProjectFs`] is the same operations over a [`BoxConnection`] (`fs.*` requests
//! and the file-read / file-write channels). [`locate_project_fs`] picks one per path through [`BoxRegistry::locate`].
//!
//! Paths in and out are always HOST paths; `BoxProjectFs` maps them to box paths (`paths.rs`) on the way in and back on the way
//! out, so callers never see a Windows box path.
//!
//! The daemon's existing host file code (the `/api/fs/*` handlers, `search.rs`, `FsTools`, the secret-files helpers) keeps its own
//! fs paths for host projects; the code written for box projects is written against this trait, and `HostProjectFs` lets it run
//! (and be compared) on the host.
use super::errors::{BoxFsUnavailableCode, BoxFsUnavailableError};
use super::paths::BoxPaths;
use async_trait::async_trait;
use orq_api_5::api_pkg::BoxFsKind;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxFileData, BoxProcess, BoxRegistry};
use orq_config_3::config_pkg::fs::FsSandboxError;
use rt::Result;
use rt::abort::AbortSignal;
use rt::stream::{Bytes, Readable};
use std::rc::Rc;

/// What a path is.
pub type ProjectFsEntryKind = BoxFsKind;

/// What [`ProjectFs::write_file`] writes (`Readable | Uint8Array | string`): pass `value.into()`.
pub type ProjectFsData = BoxFileData;

/// What [`ProjectFs::stat`] answers.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFsStat {
    pub kind: ProjectFsEntryKind,
    pub size: i64,
    pub mtime_ms: f64,
    pub mode: i64,
    /// Device + inode (`dev:ino`), for "is it the same file" checks; `None` where the box cannot tell.
    pub identity: Option<String>,
}

/// One entry of [`ProjectFs::readdir`].
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFsDirEntry {
    pub name: String,
    pub kind: ProjectFsEntryKind,
    pub size: i64,
    pub mtime_ms: f64,
}

/// Options of [`ProjectFs::read_stream`].
#[derive(Clone, Default)]
pub struct ProjectFsReadOptions {
    pub offset: Option<i64>,
    pub length: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// Options of [`ProjectFs::read`], which always names its `length`: a box sends at most that many bytes (more fails with
/// `TOO_LONG`).
#[derive(Clone)]
pub struct ProjectFsBoundedReadOptions {
    pub offset: Option<i64>,
    pub length: i64,
    pub signal: Option<AbortSignal>,
}
impl ProjectFsBoundedReadOptions {
    /// `{ length }`.
    pub fn new(length: i64) -> Self {
        Self { offset: None, length, signal: None }
    }
}
impl From<ProjectFsBoundedReadOptions> for ProjectFsReadOptions {
    fn from(options: ProjectFsBoundedReadOptions) -> Self {
        Self { offset: options.offset, length: Some(options.length), signal: options.signal }
    }
}

/// Options of [`ProjectFs::write_file`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectFsWriteOptions {
    pub mode: Option<i64>,
    /// Create missing parent directories.
    pub mkdirs: bool,
}

/// Options of [`ProjectFs::stat`]. The default follows symlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectFsStatOptions {
    /// False = lstat.
    pub follow_symlinks: bool,
}
impl Default for ProjectFsStatOptions {
    fn default() -> Self {
        Self { follow_symlinks: true }
    }
}
impl ProjectFsStatOptions {
    /// `{ followSymlinks: false }`.
    pub const LSTAT: Self = Self { follow_symlinks: false };
}

/// Options of [`ProjectFs::mkdir`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectFsMkdirOptions {
    pub recursive: bool,
}

/// Options of [`ProjectFs::rm`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectFsRmOptions {
    pub recursive: bool,
    pub force: bool,
}

rt::string_enum! {
    /// [`ProjectFs::location`].
    pub enum ProjectFsPlace { Host = "host", Box = "box" }
}

/// The file operations of a project, by absolute host path.
#[async_trait(?Send)]
pub trait ProjectFs {
    /// Where the files live.
    fn location(&self) -> ProjectFsPlace;
    /// The sandbox check of the file routes: `target` (lexically resolved) with its deepest existing ancestor realpath'd where the
    /// files live, which must be `root` or inside it (also realpath'd there). Answers the checked path in host form; an
    /// [`FsSandboxError`] when it escapes (`..`, a symlink out).
    async fn assert_inside(&self, root: &str, target: &str) -> Result<String>;
    /// `None` when nothing is there.
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>>;
    /// The entries of a directory.
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>>;
    /// The real path of `path`.
    async fn realpath(&self, path: &str) -> Result<String>;
    /// A stream of the file, or of a range of it. A file that can't be opened is an `Err` here.
    async fn read_stream(&self, path: &str, options: ProjectFsReadOptions) -> Result<Readable>;
    /// The bytes of a range, collected in memory: at most `length` bytes (fewer at the end of the file). Callers read `limit + 1`
    /// to tell a file past their limit from one at it.
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes>;
    /// Atomic where the files live supports it (the box always writes temp + rename).
    async fn write_file(&self, path: &str, data: ProjectFsData, options: ProjectFsWriteOptions) -> Result<()>;
    /// Make a directory.
    async fn mkdir(&self, path: &str, options: ProjectFsMkdirOptions) -> Result<()>;
    /// Move `from` to `to`.
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
    /// Remove a path.
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()>;
}

/// Whether a directory entry name from a box is one path segment: not empty, not `.` or `..`, without `/`, `\` or NUL. A box answers
/// its own listings, so a name like `../../x` would otherwise turn `join(dir, name)` into a path outside the directory.
pub fn is_safe_entry_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', '/', '\0'])
}

/// [`ProjectFs`] on this machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostProjectFs;

#[async_trait(?Send)]
impl ProjectFs for HostProjectFs {
    fn location(&self) -> ProjectFsPlace {
        ProjectFsPlace::Host
    }
    async fn assert_inside(&self, root: &str, target: &str) -> Result<String> {
        todo!()
    }
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        todo!()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        todo!()
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        todo!()
    }
    async fn read_stream(&self, path: &str, options: ProjectFsReadOptions) -> Result<Readable> {
        todo!()
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: ProjectFsData, options: ProjectFsWriteOptions) -> Result<()> {
        todo!()
    }
    async fn mkdir(&self, path: &str, options: ProjectFsMkdirOptions) -> Result<()> {
        todo!()
    }
    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        todo!()
    }
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()> {
        todo!()
    }
}

/// [`ProjectFs`] over a box link. Every method maps host paths to box paths and box errors to errno-style ones. A clone is the same
/// link; work that outlives the call holds one.
#[derive(Clone)]
pub struct BoxProjectFs {
    pub connection: Rc<dyn BoxConnection>,
    pub paths: BoxPaths,
}
impl BoxProjectFs {
    /// The files behind `connection`.
    pub fn new(connection: Rc<dyn BoxConnection>) -> Self {
        let paths = BoxPaths::new(connection.paths());
        Self { connection, paths }
    }

    /// The box's id.
    pub fn box_id(&self) -> &str {
        self.connection.box_id()
    }

    /// Box path of a host path; fails on a relative one.
    pub fn to_box(&self, host_path: &str) -> Result<String> {
        self.paths.to_box(host_path)
    }

    /// Host path of a box path the box answered with; an [`FsSandboxError`] when the box answered a path outside the mapping.
    pub fn to_host(&self, box_path: &str) -> Result<String> {
        self.paths.to_host(box_path).ok_or_else(|| FsSandboxError::new(format!("Path is outside the sandbox: {box_path}")).into())
    }

    /// realpath of a BOX path, answered as a box path.
    pub async fn realpath_box(&self, box_path: &str) -> Result<String> {
        todo!()
    }

    /// Set a file's mode.
    pub async fn chmod(&self, path: &str, mode: i64) -> Result<()> {
        todo!()
    }

    /// A process in the box; unlike [`BoxConnection::exec`]'s, `options.cwd` is a HOST path (mapped here). Fails while the link is
    /// down.
    pub fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        todo!()
    }

    /// The error of a call made while the link is down.
    pub fn not_connected(&self) -> BoxFsUnavailableError {
        BoxFsUnavailableError::new(
            BoxFsUnavailableCode::BoxNotReady,
            self.box_id(),
            "The project's box is not connected right now. Try again once it is back.",
        )
    }
}

#[async_trait(?Send)]
impl ProjectFs for BoxProjectFs {
    fn location(&self) -> ProjectFsPlace {
        ProjectFsPlace::Box
    }
    async fn assert_inside(&self, root: &str, target: &str) -> Result<String> {
        todo!()
    }
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        todo!()
    }
    /// Names come from the box: one that is no single path segment is dropped (see [`is_safe_entry_name`]).
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        todo!()
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        todo!()
    }
    async fn read_stream(&self, path: &str, options: ProjectFsReadOptions) -> Result<Readable> {
        todo!()
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: ProjectFsData, options: ProjectFsWriteOptions) -> Result<()> {
        todo!()
    }
    async fn mkdir(&self, path: &str, options: ProjectFsMkdirOptions) -> Result<()> {
        todo!()
    }
    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        todo!()
    }
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()> {
        todo!()
    }
}

/// Where a path's files live.
#[derive(Clone)]
pub enum ProjectFsLocation {
    Host,
    Box {
        box_id: String,
        /// The box project's host path: the sandbox root of every box path below it.
        project_root: String,
        fs: BoxProjectFs,
    },
}

/// Where `path` lives: the host (no registry, the plugin off, a host project) or a ready box. A box that cannot be used is a
/// [`BoxFsUnavailableError`].
pub fn locate_project_fs(registry: Option<&dyn BoxRegistry>, path: &str) -> Result<ProjectFsLocation> {
    todo!()
}
