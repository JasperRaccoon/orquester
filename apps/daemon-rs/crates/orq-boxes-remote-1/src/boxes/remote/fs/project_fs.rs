//! Port of apps/daemon/src/boxes/remote/fs/project-fs.ts
//!
//! [`ProjectFs`]: the file operations every file feature needs, against the place a project's files live.
//! [`HostProjectFs`] is `rt::fs` on this machine; [`BoxProjectFs`] is the same operations over a [`BoxConnection`] (`fs.*` requests
//! and the file-read / file-write channels). [`locate_project_fs`] picks one per path through [`BoxRegistry::locate`].
//!
//! Paths in and out are always HOST paths; `BoxProjectFs` maps them to box paths (`paths.rs`) on the way in and back on the way
//! out, so callers never see a Windows box path.
//!
//! The daemon's existing host file code (the `/api/fs/*` handlers, `search.rs`, `FsTools`, the secret-files helpers) keeps its own
//! fs paths for host projects; the code written for box projects is written against this trait, and `HostProjectFs` lets it run
//! (and be compared) on the host.
use super::errors::{BoxFsUnavailableCode, BoxFsUnavailableError, errno_of, link_down_error};
use super::paths::{BoxPaths, host_join};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    BoxFsChmodParams, BoxFsKind, BoxFsMkdirParams, BoxFsRenameParams, BoxFsRmParams, BoxFsStatParams, BoxPathParams, box_methods,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxFileData, BoxProcess, BoxReadFileOptions, BoxRegistry, BoxWriteFileOptions, ProjectLocation,
};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use rt::abort::AbortSignal;
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions, WriteStreamOptions};
use rt::path::posix;
use rt::stream::{Bytes, Readable, pipeline};
use rt::{Deferred, Error, Result};
use std::future::Future;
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

/// Options of [`ProjectFs::rename`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectFsRenameOptions {
    /// Fail with `EEXIST` on anything at the target (files only); an older `orq-agent` ignores it.
    pub no_replace: bool,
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
    /// Move `from` to `to`, replacing a file there.
    async fn rename(&self, from: &str, to: &str, options: ProjectFsRenameOptions) -> Result<()>;
    /// Remove a path.
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()>;
}

fn kind_of(is_file: bool, is_directory: bool, is_symbolic_link: bool) -> ProjectFsEntryKind {
    match () {
        () if is_symbolic_link => ProjectFsEntryKind::Symlink,
        () if is_directory => ProjectFsEntryKind::Dir,
        () if is_file => ProjectFsEntryKind::File,
        () => ProjectFsEntryKind::Other,
    }
}

/// Whether a directory entry name from a box is one path segment: not empty, not `.` or `..`, without `/`, `\` or NUL. A box answers
/// its own listings, so a name like `../../x` would otherwise turn `join(dir, name)` into a path outside the directory.
pub fn is_safe_entry_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', '/', '\0'])
}

fn assert_read_length(length: i64) -> Result<()> {
    if (0..=rt::num::MAX_SAFE_INTEGER).contains(&length) {
        return Ok(());
    }
    Err(Error::range_error(format!("A read needs a length in bytes (got {length})")))
}

/// The stream's bytes; more than `length` (a box ignoring the range it was asked for) fails.
async fn collect(stream: Readable, length: i64) -> Result<Bytes> {
    let mut bytes = Vec::new();
    let mut chunks = stream.iter();
    while let Some(chunk) = chunks.next().await {
        bytes.extend_from_slice(&chunk?);
        if bytes.len() as i64 > length {
            stream.destroy();
            return Err(Error::range_error(format!("Read more than the {length} bytes asked for")));
        }
    }
    Ok(bytes.into())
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
        assert_inside_fs_root(root, target).await
    }
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        let found = if options.follow_symlinks { fs::stat(path).await } else { fs::lstat(path).await };
        match found {
            Ok(s) => Ok(Some(ProjectFsStat {
                kind: kind_of(s.is_file(), s.is_directory(), s.is_symbolic_link()),
                size: s.size,
                mtime_ms: s.mtime_ms(),
                mode: s.mode,
                identity: Some(format!("{}:{}", s.dev, s.ino)),
            })),
            Err(error) if errno_of(&error) == Some("ENOENT") => Ok(None),
            Err(error) => Err(error),
        }
    }
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        let dirents = fs::readdir_types(path).await?;
        let entries = dirents.into_iter().map(|dirent| {
            let full = posix::join(&[path, &dirent.name]);
            async move {
                let stats = fs::lstat(&full).await.ok();
                ProjectFsDirEntry {
                    kind: kind_of(dirent.is_file(), dirent.is_directory(), dirent.is_symbolic_link()),
                    name: dirent.name,
                    size: stats.as_ref().map_or(0, |s| s.size),
                    mtime_ms: stats.as_ref().map_or(0.0, |s| s.mtime_ms()),
                }
            }
        });
        Ok(rt::promise::all_settled(entries).await)
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        fs::realpath(path).await
    }
    async fn read_stream(&self, path: &str, options: ProjectFsReadOptions) -> Result<Readable> {
        let start = options.offset.unwrap_or(0);
        if options.length == Some(0) {
            return Ok(Readable::from_chunks(Vec::<Bytes>::new()));
        }
        let end = options.length.map(|length| start + length - 1);
        let stream = fs::create_read_stream(path, ReadStreamOptions { start: Some(start), end, signal: options.signal, ..Default::default() });
        // Surface ENOENT/EISDIR here, like the box's channel open does.
        let opened: Deferred<Result<()>> = Deferred::new();
        let (open, failed) = (opened.clone(), opened.clone());
        stream.on_open(move |_| {
            open.resolve(Ok(()));
        });
        stream.once_error(move |error| {
            failed.reject(error.clone());
        });
        opened.promise().await?;
        Ok(stream.into())
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        assert_read_length(options.length)?;
        let length = options.length;
        collect(self.read_stream(path, options.into()).await?, length).await
    }
    async fn write_file(&self, path: &str, data: ProjectFsData, options: ProjectFsWriteOptions) -> Result<()> {
        if options.mkdirs {
            fs::mkdir(&posix::dirname(path), MkdirOptions::RECURSIVE).await?;
        }
        let tmp = format!("{path}.orq-tmp-{}-{}", rt::process::pid(), rt::time::now_ms());
        let source = match data {
            ProjectFsData::Stream(stream) => stream,
            ProjectFsData::Bytes(bytes) => Readable::from_chunks([bytes]),
            ProjectFsData::Text(text) => Readable::from_chunks([Bytes::from(text)]),
        };
        let write = async {
            let target = fs::create_write_stream(&tmp, WriteStreamOptions { flags: Some("wx"), mode: options.mode, ..Default::default() });
            pipeline(&[&source, &target]).await?;
            fs::rename(&tmp, path).await
        };
        if let Err(error) = write.await {
            let _ = fs::rm(&tmp, RmOptions::new().force(true)).await;
            return Err(error);
        }
        Ok(())
    }
    async fn mkdir(&self, path: &str, options: ProjectFsMkdirOptions) -> Result<()> {
        fs::mkdir(path, MkdirOptions::new().recursive(options.recursive)).await?;
        Ok(())
    }
    async fn rename(&self, from: &str, to: &str, _: ProjectFsRenameOptions) -> Result<()> {
        fs::rename(from, to).await
    }
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()> {
        fs::rm(path, RmOptions::new().recursive(options.recursive).force(options.force)).await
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
        self.call(self.connection.request(box_methods::FsRealpath, BoxPathParams { path: box_path.to_owned() }, Default::default())).await
    }

    /// Set a file's mode.
    pub async fn chmod(&self, path: &str, mode: i64) -> Result<()> {
        self.call(async { self.connection.request(box_methods::FsChmod, BoxFsChmodParams { path: self.to_box(path)?, mode }, Default::default()).await }).await
    }

    /// A process in the box; unlike [`BoxConnection::exec`]'s, `options.cwd` is a HOST path (mapped here). Fails while the link is
    /// down.
    pub fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        if !self.connection.connected() {
            return Err(self.not_connected().into());
        }
        let cwd = options.cwd.as_deref().map(|cwd| self.to_box(cwd)).transpose()?;
        self.connection.exec(BoxExecOptions { cwd, ..options })
    }

    /// Run one box call: refused at once while the link is down; a link that drops mid-call answers 409. (A box's own error is
    /// already an `Error` with an errno-style `code`.)
    async fn call<T>(&self, run: impl Future<Output = Result<T>>) -> Result<T> {
        if !self.connection.connected() {
            return Err(self.not_connected().into());
        }
        run.await.map_err(|error| link_down_error(&error, self.box_id()).map_or(error, Error::from))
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
        let resolved_root = posix::resolve(&[root]);
        let resolved = posix::resolve(&[target]);
        let root_box = self.to_box(&resolved_root)?;
        let real_root = self.realpath_box(&root_box).await.unwrap_or(root_box);
        // The deepest existing ancestor of the target, realpath'd in the box, plus the missing tail.
        let mut ancestor = resolved.clone();
        let real_ancestor = loop {
            match self.realpath_box(&self.to_box(&ancestor)?).await {
                Ok(real) => break Some(real),
                Err(error) if error.is::<BoxFsUnavailableError>() => return Err(error),
                Err(_) => {}
            }
            let parent = posix::dirname(&ancestor);
            if parent == ancestor {
                break None;
            }
            ancestor = parent;
        };
        let tail = posix::relative(&ancestor, &resolved);
        let tail_segments: Vec<&str> = if tail.is_empty() { Vec::new() } else { tail.split('/').collect() };
        let real_ancestor = match real_ancestor {
            Some(real) => real,
            None => self.to_box(&ancestor)?,
        };
        let final_box = self.paths.join(&real_ancestor, &tail_segments);
        let Some(inside) = self.paths.segments_inside(&real_root, &final_box) else {
            return Err(FsSandboxError::new(format!("Path is outside the sandbox: {target}")).into());
        };
        // Answered under the root's HOST spelling: a box whose root realpaths elsewhere (macOS `/var` → `/private/var`) still
        // answers the host path every store knows.
        Ok(host_join(&resolved_root, &inside))
    }
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        let found = self
            .call(async {
                let params = BoxFsStatParams { path: self.to_box(path)?, follow_symlinks: (!options.follow_symlinks).then_some(false) };
                self.connection.request(box_methods::FsStat, params, Default::default()).await
            })
            .await?;
        Ok(found.map(|found| ProjectFsStat { kind: found.kind, size: found.size, mtime_ms: found.mtime_ms, mode: found.mode, identity: found.identity }))
    }
    /// Names come from the box: one that is no single path segment is dropped (see [`is_safe_entry_name`]).
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        let entries = self
            .call(async { self.connection.request(box_methods::FsReaddir, BoxPathParams { path: self.to_box(path)? }, Default::default()).await })
            .await?;
        Ok(entries
            .into_iter()
            .filter(|entry| is_safe_entry_name(&entry.name))
            .map(|entry| ProjectFsDirEntry { name: entry.name, kind: entry.kind, size: entry.size, mtime_ms: entry.mtime_ms })
            .collect())
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        self.to_host(&self.realpath_box(&self.to_box(path)?).await?)
    }
    async fn read_stream(&self, path: &str, options: ProjectFsReadOptions) -> Result<Readable> {
        if options.length == Some(0) {
            return Ok(Readable::from_chunks(Vec::<Bytes>::new()));
        }
        let ProjectFsReadOptions { offset, length, signal } = options;
        self.call(async { self.connection.read_file(&self.to_box(path)?, BoxReadFileOptions { offset, length, signal }).await }).await
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        assert_read_length(options.length)?;
        let length = options.length;
        let stream = self.read_stream(path, options.into()).await?;
        self.call(collect(stream, length)).await
    }
    async fn write_file(&self, path: &str, data: ProjectFsData, options: ProjectFsWriteOptions) -> Result<()> {
        let write = BoxWriteFileOptions { mode: options.mode, mkdirs: options.mkdirs.then_some(true) };
        self.call(async { self.connection.write_file(&self.to_box(path)?, data, write).await }).await
    }
    async fn mkdir(&self, path: &str, options: ProjectFsMkdirOptions) -> Result<()> {
        self.call(async {
            let params = BoxFsMkdirParams { path: self.to_box(path)?, recursive: Some(options.recursive), mode: None };
            self.connection.request(box_methods::FsMkdir, params, Default::default()).await
        })
        .await
    }
    async fn rename(&self, from: &str, to: &str, options: ProjectFsRenameOptions) -> Result<()> {
        self.call(async {
            let params = BoxFsRenameParams { from: self.to_box(from)?, to: self.to_box(to)?, no_replace: options.no_replace.then_some(true) };
            self.connection.request(box_methods::FsRename, params, Default::default()).await
        })
        .await
    }
    async fn rm(&self, path: &str, options: ProjectFsRmOptions) -> Result<()> {
        self.call(async {
            // Both flags always explicit: an `orq-agent` passing an absent one on as `undefined` must not refuse the call.
            let params = BoxFsRmParams { path: self.to_box(path)?, recursive: Some(options.recursive), force: Some(options.force) };
            self.connection.request(box_methods::FsRm, params, Default::default()).await
        })
        .await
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
    let Some(registry) = registry.filter(|_| path.starts_with('/')) else { return Ok(ProjectFsLocation::Host) };
    let ProjectLocation::Box { box_id, record, connection } = registry.locate(&posix::resolve(&[path])) else { return Ok(ProjectFsLocation::Host) };
    let unavailable = |code, message: &str| Err(BoxFsUnavailableError::new(code, box_id.clone(), message).into());
    match record.state.as_str() {
        "destroyed" => return unavailable(BoxFsUnavailableCode::BoxDestroyed, "This project's box was destroyed; its files are gone."),
        "destroying" => return unavailable(BoxFsUnavailableCode::BoxDestroyed, "This project's box is being destroyed."),
        "destroy-failed" => return unavailable(BoxFsUnavailableCode::BoxNotReady, "This project's box could not be destroyed; retry the delete."),
        _ => {}
    }
    let Some(project) = record.project.as_ref().and_then(Option::as_ref).filter(|project| !project.path.is_empty()) else {
        return unavailable(BoxFsUnavailableCode::BoxNotReady, "This project's box has no project record yet.");
    };
    let Some(connection) = connection.filter(|connection| connection.connected()) else {
        return unavailable(
            BoxFsUnavailableCode::BoxNotReady,
            if record.state == "provisioning" {
                "This project's box is still being set up."
            } else {
                "This project's box is not connected right now. Try again once it is back."
            },
        );
    };
    let project_root = posix::resolve(&[&project.path]);
    Ok(ProjectFsLocation::Box { box_id, project_root, fs: BoxProjectFs::new(connection) })
}
