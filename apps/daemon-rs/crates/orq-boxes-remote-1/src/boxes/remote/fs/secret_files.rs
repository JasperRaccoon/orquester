//! Port of apps/daemon/src/boxes/remote/fs/secret-files.ts
//!
//! The "Secret files" plugin for box projects: a vault's files are the clone's runtime config, so for a clone that lives
//! in a box they are read, written and watched IN THE BOX (through [`BoxProjectFs`], git run in the box, and `fs.watch` events) with
//! the same safety rules as on the host (`files.rs`):
//!
//! - every parent below the clone root a real directory (no symlink, no nested repository), the file a regular file whose realpath
//!   stays in the clone;
//! - reads capped at SECRET_FILE_MAX_BYTES, retried when the file is swapped between the checks and the read (the identity is
//!   compared after the read);
//! - writes land in a temp file beside the target, whose realpath must be the path asked for (a parent swapped for a symlink is
//!   caught), then are renamed into place; `create_only` never replaces anything (a hard link `ln` in a POSIX box; elsewhere a rename
//!   that refuses a taken name);
//! - a clone root whose realpath leaves the workspaces root is never written.
//!
//! [`box_aware_secret_file_io`] hands the service one set of file operations that picks the host helpers or these per clone path,
//! so the service itself is the same for both.
use super::errors::{BoxFsUnavailableError, errno_of};
use super::exec::{BoxCommandOptions, run_box_command};
use super::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsLocation, ProjectFsRenameOptions, ProjectFsRmOptions, ProjectFsStat,
    ProjectFsStatOptions, ProjectFsWriteOptions, locate_project_fs,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxFsUnwatchParams, BoxFsWatchParams, BoxOs, SECRET_FILE_MAX_BYTES, box_methods, secret_file_path_problem};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxRegistry};
use orq_secret_files_1::secret_files::files::{
    CloneFileError, CloneFileRead, CloneFileRefusal, EXISTS_MESSAGE, GitRunner, REFUSAL_MESSAGES, UNREADABLE_CODES, WriteCloneFileOptions,
    default_git_runner, read_clone_file, scan_candidates, tracked_paths, write_clone_file,
};
use orq_secret_files_2::secret_files::service::{
    SecretFilesDirIdentityFn, SecretFilesFileOps, SecretFilesWatchChange, SecretFilesWatchFailure, SecretFilesWatchFn, SecretFilesWatchHandle,
    default_dir_identity, default_watch,
};
use rt::abort::{AbortSignal, abort_error};
use rt::events::Subscription;
use rt::json::Value;
use rt::path::posix;
use rt::{Error, Result, crypto};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const READ_ATTEMPTS: usize = 3;

enum Inspected {
    File { abs: String, parent_abs: String, root_real: String, stats: ProjectFsStat },
    /// No file, and no directory for it.
    NoParent,
    Missing { abs: String, parent_abs: String, root_real: String },
    Refused(CloneFileRefusal),
}

enum PathProblem {
    Missing,
    Refused(CloneFileRefusal),
}

/// As `files.rs`: an fs error met while resolving a path, as a result; anything else is an `Err`.
fn classify_path_error(error: Error) -> Result<PathProblem> {
    if error.is::<BoxFsUnavailableError>() {
        return Ok(PathProblem::Refused(CloneFileRefusal::Unreadable));
    }
    match errno_of(&error) {
        Some("ENOENT" | "ENOTDIR") => Ok(PathProblem::Missing),
        Some("ELOOP") => Ok(PathProblem::Refused(CloneFileRefusal::Symlink)),
        Some(code) if UNREADABLE_CODES.contains(&code) => Ok(PathProblem::Refused(CloneFileRefusal::Unreadable)),
        _ => Err(error),
    }
}

fn is_inside(root_real: &str, candidate: &str) -> bool {
    candidate.strip_prefix(root_real).is_some_and(|rest| root_real.ends_with('/') || rest.starts_with('/'))
}

fn segments_of(rel_path: &str) -> Result<Vec<&str>> {
    if let Some(problem) = secret_file_path_problem(rel_path) {
        return Err(Error::new(format!("Invalid secret file path: {problem}")));
    }
    Ok(rel_path.split('/').collect())
}

/// An lstat whose "nothing there" errors read as `None`, and whose other path errors are the refusal.
async fn lstat(fs: &BoxProjectFs, path: &str) -> Result<std::result::Result<Option<ProjectFsStat>, CloneFileRefusal>> {
    match fs.stat(path, ProjectFsStatOptions::LSTAT).await {
        Ok(stats) => Ok(Ok(stats)),
        Err(error) => match classify_path_error(error)? {
            PathProblem::Missing => Ok(Ok(None)),
            PathProblem::Refused(refusal) => Ok(Err(refusal)),
        },
    }
}

/// `files.rs`'s `inspect`, in the box (host-form paths throughout; the box realpaths).
async fn inspect(fs: &BoxProjectFs, clone_root: &str, rel_path: &str) -> Result<Inspected> {
    let segments = segments_of(rel_path)?;
    let root_real = match fs.realpath(clone_root).await {
        Ok(real) => real,
        Err(error) => {
            return Ok(match classify_path_error(error)? {
                PathProblem::Missing => Inspected::NoParent,
                PathProblem::Refused(refusal) => Inspected::Refused(refusal),
            });
        }
    };
    let (name, folders) = segments.split_last().map_or(("", &[][..]), |(name, folders)| (*name, folders));
    let mut parent_abs = root_real.clone();
    for folder in folders {
        let next = posix::join(&[&parent_abs, folder]);
        let stats = match lstat(fs, &next).await? {
            Ok(stats) => stats,
            Err(refusal) => return Ok(Inspected::Refused(refusal)),
        };
        match stats.map(|stats| stats.kind) {
            Some(ProjectFsEntryKind::Symlink) => return Ok(Inspected::Refused(CloneFileRefusal::Symlink)),
            Some(ProjectFsEntryKind::Dir) => {}
            _ => return Ok(Inspected::NoParent),
        }
        // Another repository's ground (a nested repo, submodule or linked worktree).
        match lstat(fs, &posix::join(&[&next, ".git"])).await? {
            Ok(Some(_)) => return Ok(Inspected::Refused(CloneFileRefusal::Outside)),
            Ok(None) => {}
            Err(refusal) => return Ok(Inspected::Refused(refusal)),
        }
        parent_abs = next;
    }
    let abs = posix::join(&[&parent_abs, name]);
    let stats = match lstat(fs, &abs).await? {
        Ok(Some(stats)) => stats,
        Ok(None) => return Ok(Inspected::Missing { abs, parent_abs, root_real }),
        Err(refusal) => return Ok(Inspected::Refused(refusal)),
    };
    if stats.kind == ProjectFsEntryKind::Symlink {
        return Ok(Inspected::Refused(CloneFileRefusal::Symlink));
    }
    if stats.kind != ProjectFsEntryKind::File {
        return Ok(Inspected::Refused(CloneFileRefusal::NotAFile));
    }
    let real = match fs.realpath(&abs).await {
        Ok(real) => real,
        Err(error) => {
            return Ok(match classify_path_error(error)? {
                PathProblem::Missing => Inspected::Missing { abs, parent_abs, root_real },
                PathProblem::Refused(refusal) => Inspected::Refused(refusal),
            });
        }
    };
    if !is_inside(&root_real, &real) {
        return Ok(Inspected::Refused(CloneFileRefusal::Outside));
    }
    if stats.size > SECRET_FILE_MAX_BYTES as i64 {
        return Ok(Inspected::Refused(CloneFileRefusal::TooLarge));
    }
    Ok(Inspected::File { abs, parent_abs, root_real, stats })
}

/// True when the entry at `abs` is still the very file `expected` described (same identity, a regular file).
fn same_file(now: Option<&ProjectFsStat>, expected: &ProjectFsStat) -> bool {
    let Some(now) = now.filter(|now| now.kind == ProjectFsEntryKind::File) else { return false };
    match (&now.identity, &expected.identity) {
        (Some(now), Some(expected)) => now == expected,
        // A box that reports no identity (Windows): the same size and modification time.
        _ => now.size == expected.size && now.mtime_ms == expected.mtime_ms,
    }
}

/// `read_clone_file` for a clone in a box.
pub async fn read_box_clone_file(fs: &BoxProjectFs, clone_root: &str, rel_path: &str) -> Result<CloneFileRead> {
    for _ in 0..READ_ATTEMPTS {
        let (abs, stats) = match inspect(fs, clone_root, rel_path).await? {
            Inspected::NoParent => return Ok(CloneFileRead::Missing { parent_exists: false }),
            Inspected::Missing { .. } => return Ok(CloneFileRead::Missing { parent_exists: true }),
            Inspected::Refused(refusal) => return Ok(CloneFileRead::Refused { refusal }),
            Inspected::File { abs, stats, .. } => (abs, stats),
        };
        // At most MAX + 1 bytes whatever the size said: a file growing under us is still capped.
        let content = match fs.read(&abs, ProjectFsBoundedReadOptions::new(SECRET_FILE_MAX_BYTES as i64 + 1)).await {
            Ok(content) => content,
            Err(error) => match classify_path_error(error)? {
                PathProblem::Missing => continue,
                PathProblem::Refused(refusal) => return Ok(CloneFileRead::Refused { refusal }),
            },
        };
        // The box reads by path: prove afterwards that it read the file the walk checked.
        let after = match lstat(fs, &abs).await? {
            Ok(after) => after,
            Err(refusal) => return Ok(CloneFileRead::Refused { refusal }),
        };
        if !same_file(after.as_ref(), &stats) {
            continue;
        }
        if content.len() > SECRET_FILE_MAX_BYTES {
            return Ok(CloneFileRead::Refused { refusal: CloneFileRefusal::TooLarge });
        }
        return Ok(CloneFileRead::File { content: content.to_vec(), mode: (stats.mode & 0o777) as u32, mtime_ms: stats.mtime_ms });
    }
    Ok(CloneFileRead::Refused { refusal: CloneFileRefusal::Unreadable })
}

fn refused(refusal: CloneFileRefusal) -> Error {
    CloneFileError::refused(&REFUSAL_MESSAGES[refusal], refusal).into()
}

fn parent_missing() -> Error {
    CloneFileError::parent_missing("The file's folder doesn't exist in this project.").into()
}

const FORCE: ProjectFsRmOptions = ProjectFsRmOptions { recursive: false, force: true };

/// `write_clone_file` for a clone in a box.
pub async fn write_box_clone_file(
    fs: &BoxProjectFs,
    clone_root: &str,
    rel_path: &str,
    content: &[u8],
    mode: Option<u32>,
    options: WriteCloneFileOptions,
) -> Result<()> {
    if content.len() > SECRET_FILE_MAX_BYTES {
        return Err(refused(CloneFileRefusal::TooLarge));
    }
    let (is_file, abs, parent_abs, root_real) = match inspect(fs, clone_root, rel_path).await? {
        Inspected::Refused(refusal) => return Err(refused(refusal)),
        Inspected::NoParent => return Err(parent_missing()),
        Inspected::Missing { abs, parent_abs, root_real } => (false, abs, parent_abs, root_real),
        Inspected::File { abs, parent_abs, root_real, .. } => (true, abs, parent_abs, root_real),
    };
    if let Some(contained_in) = &options.contained_in {
        // Compared realpath to realpath in the box, so a box whose paths realpath elsewhere (macOS `/var` → `/private/var`) is
        // judged on the same spelling.
        let root_of = fs.realpath(contained_in).await.ok();
        if !root_of.is_some_and(|root_of| root_real == root_of || is_inside(&root_of, &root_real)) {
            return Err(refused(CloneFileRefusal::Outside));
        }
    }
    if options.create_only && is_file {
        return Err(CloneFileError::exists(EXISTS_MESSAGE).into());
    }
    let file_mode = i64::from(mode.unwrap_or(0o600) & 0o777);
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let tmp = posix::join(&[&parent_abs, &format!(".{name}.{}.orq-tmp", crypto::random_hex(8))]);
    let created = Cell::new(false);
    let landed = async {
        fs.write_file(&tmp, content.into(), ProjectFsWriteOptions { mode: Some(file_mode), mkdirs: false }).await?;
        created.set(true);
        // The umask may have narrowed the create mode.
        fs.chmod(&tmp, file_mode).await?;
        // A parent swapped for a symlink after the walk would have put the temp file elsewhere.
        let tmp_real = fs.realpath(&tmp).await?;
        if tmp_real != tmp || !is_inside(&root_real, &tmp_real) {
            return Err(refused(CloneFileRefusal::Symlink));
        }
        if options.create_only {
            create_from(fs, &tmp, &abs).await?;
            let _ = fs.rm(&tmp, FORCE).await;
            created.set(false);
            return Ok(());
        }
        // Re-check the target right before the rename (a rename replaces a link, never follows it).
        match fs.stat(&abs, ProjectFsStatOptions::LSTAT).await?.map(|again| again.kind) {
            Some(ProjectFsEntryKind::Symlink) => return Err(refused(CloneFileRefusal::Symlink)),
            Some(kind) if kind != ProjectFsEntryKind::File => return Err(refused(CloneFileRefusal::NotAFile)),
            _ => {}
        }
        fs.rename(&tmp, &abs, Default::default()).await?;
        created.set(false);
        Ok(())
    };
    let Err(error) = landed.await else { return Ok(()) };
    if created.get() {
        let _ = fs.rm(&tmp, FORCE).await;
    }
    if error.is::<CloneFileError>() {
        return Err(error);
    }
    Err(match errno_of(&error) {
        Some("ELOOP") => refused(CloneFileRefusal::Symlink),
        Some("ENOENT" | "ENOTDIR") => parent_missing(),
        _ => error,
    })
}

/// Create `abs` from the written temp file without replacing anything. A POSIX box has `ln` (link(2): fails when anything is at the
/// path). Without hard links (a Windows box, a file system that refuses them) the rename itself refuses a taken name; the check
/// before it is for an older `orq-agent`, which ignores `no_replace`.
async fn create_from(fs: &BoxProjectFs, tmp: &str, abs: &str) -> Result<()> {
    if fs.connection.sys().os != BoxOs::Win32 {
        let options = BoxCommandOptions {
            command: "ln".into(),
            args: vec!["--".into(), fs.to_box(tmp)?, fs.to_box(abs)?],
            timeout_ms: Some(30_000),
            max_stdout_bytes: Some(64 * 1024),
            ..Default::default()
        };
        if run_box_command(fs, options).await?.code == Some(0) {
            return Ok(());
        }
    }
    if fs.stat(abs, ProjectFsStatOptions::LSTAT).await?.is_some() {
        return Err(CloneFileError::exists(EXISTS_MESSAGE).into());
    }
    match fs.rename(tmp, abs, ProjectFsRenameOptions { no_replace: true }).await {
        Err(error) if errno_of(&error) == Some("EEXIST") => Err(CloneFileError::exists(EXISTS_MESSAGE).into()),
        renamed => renamed,
    }
}

/// `git` run in the box, with the host runner's environment and bounds. Fails on a non-zero exit or abort.
pub fn box_git_runner(fs: &BoxProjectFs) -> GitRunner {
    let fs = fs.clone();
    Rc::new(move |cwd, args, signal| {
        let fs = fs.clone();
        Box::pin(async move {
            let subcommand = args.first().cloned().unwrap_or_default();
            let options = BoxCommandOptions {
                command: "git".into(),
                args,
                cwd: Some(cwd),
                env: Some(IndexMap::from([("GIT_OPTIONAL_LOCKS".into(), "0".into()), ("GIT_TERMINAL_PROMPT".into(), "0".into())])),
                signal: signal.clone(),
                timeout_ms: Some(30_000),
                max_stdout_bytes: Some(32 * 1024 * 1024),
                stdin: None,
            };
            let run = run_box_command(&fs, options).await?;
            if let Some(signal) = signal.filter(AbortSignal::aborted) {
                return Err(signal.reason().unwrap_or_else(abort_error));
            }
            if run.code != Some(0) || run.overflow || run.timed_out {
                let why = match run.code {
                    _ if run.timed_out => "timed out".to_owned(),
                    _ if run.overflow => "output too large".to_owned(),
                    Some(code) => format!("exit {code}"),
                    None => "exit null".to_owned(),
                };
                return Err(Error::new(format!("git {subcommand} failed in the box ({why}).")));
            }
            Ok(rt::stream::text(&run.stdout).into_owned())
        })
    })
}

/// A [`watch_box_dir`].
struct BoxDirWatch {
    connection: Rc<dyn BoxConnection>,
    watch_id: String,
    closed: Cell<bool>,
    /// A failed watch is dead: it reports once, then stays silent until the service closes it.
    dead: Cell<bool>,
    listening: RefCell<Vec<Subscription>>,
    on_error: SecretFilesWatchFailure,
}
impl BoxDirWatch {
    fn stop_listening(&self) {
        let listening = std::mem::take(&mut *self.listening.borrow_mut());
        listening.iter().for_each(Subscription::off);
    }
    fn fail(&self, error: &Error) {
        if self.closed.get() || self.dead.replace(true) {
            return;
        }
        self.stop_listening();
        (self.on_error)(error);
    }
}
impl SecretFilesWatchHandle for BoxDirWatch {
    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.stop_listening();
        if self.connection.connected() {
            let (connection, watch_id) = (self.connection.clone(), self.watch_id.clone());
            rt::spawn(async move {
                let _ = connection.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id }, Default::default()).await;
            })
            .detach();
        }
    }
}

/// Watch one directory of a box clone (non-recursive) through `fs.watch`. The box's watch dies with the link, so a link drop or
/// return reports a change (the service's check runs and re-arms) and then the watch as failed. Fails while the link is down.
pub fn watch_box_dir(
    fs: &BoxProjectFs,
    dir: &str,
    on_change: SecretFilesWatchChange,
    on_error: SecretFilesWatchFailure,
) -> Result<Rc<dyn SecretFilesWatchHandle>> {
    let watch = Rc::new(BoxDirWatch {
        connection: fs.connection.clone(),
        watch_id: format!("secret-files:{}", crypto::random_uuid()),
        closed: Cell::new(false),
        dead: Cell::new(false),
        listening: RefCell::default(),
        on_error,
    });
    let (this, changed, paths) = (watch.clone(), on_change.clone(), fs.paths.clone());
    let events = fs.connection.on_event(
        "fs.change",
        Rc::new(move |event| {
            if this.closed.get() || event.get("watchId").and_then(Value::as_str) != Some(this.watch_id.as_str()) {
                return;
            }
            let Some(changes) = event.get("changes").and_then(Value::as_array).filter(|changes| !changes.is_empty()) else {
                return changed(None);
            };
            for change in changes {
                let name = change.get("path").and_then(Value::as_str).map(|path| paths.api.basename(path));
                changed(name.as_deref());
            }
        }),
    );
    let this = watch.clone();
    let status = fs.connection.on_status(Rc::new(move |_| {
        if this.closed.get() {
            return;
        }
        on_change(None);
        this.fail(&Error::new("The box link changed; the watch is re-armed by the next check."));
    }));
    watch.listening.borrow_mut().extend([events, status]);
    if !fs.connection.connected() {
        return Err(fs.not_connected().into());
    }
    let params = BoxFsWatchParams { watch_id: watch.watch_id.clone(), path: fs.to_box(dir)?, recursive: false, ignore: None };
    let this = watch.clone();
    rt::spawn(async move {
        if let Err(error) = this.connection.request(box_methods::FsWatch, params, Default::default()).await {
            this.fail(&error);
        }
    })
    .detach();
    Ok(watch)
}

/// The disk operations of `SecretFilesServiceOptions`.
#[derive(Clone)]
pub struct BoxAwareSecretFileIo {
    pub files: Rc<dyn SecretFilesFileOps>,
    pub watch: SecretFilesWatchFn,
    pub dir_identity: SecretFilesDirIdentityFn,
}

type Boxes = Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>;

/// The box files behind a host path; `None` for a host project.
fn box_fs(boxes: &Boxes, path: &str) -> Result<Option<BoxProjectFs>> {
    Ok(match locate_project_fs(boxes().as_deref(), path)? {
        ProjectFsLocation::Box { fs, .. } => Some(fs),
        ProjectFsLocation::Host => None,
    })
}

struct BoxAwareFileOps(Boxes);
impl BoxAwareFileOps {
    fn git(&self, clone_root: &str) -> Result<GitRunner> {
        Ok(box_fs(&self.0, clone_root)?.map_or_else(default_git_runner, |fs| box_git_runner(&fs)))
    }
}
#[async_trait(?Send)]
impl SecretFilesFileOps for BoxAwareFileOps {
    async fn read_clone_file(&self, clone_root: &str, rel_path: &str) -> Result<CloneFileRead> {
        match box_fs(&self.0, clone_root) {
            Ok(Some(fs)) => read_box_clone_file(&fs, clone_root, rel_path).await,
            Ok(None) => read_clone_file(clone_root, rel_path).await,
            Err(error) if error.is::<BoxFsUnavailableError>() => Ok(CloneFileRead::Refused { refusal: CloneFileRefusal::Unreadable }),
            Err(error) => Err(error),
        }
    }
    async fn write_clone_file(&self, clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> Result<()> {
        match box_fs(&self.0, clone_root)? {
            Some(fs) => write_box_clone_file(&fs, clone_root, rel_path, content, mode, options).await,
            None => write_clone_file(clone_root, rel_path, content, mode, options).await,
        }
    }
    async fn scan_candidates(&self, clone_root: &str, signal: Option<AbortSignal>) -> Result<Vec<String>> {
        match self.git(clone_root) {
            Ok(git) => Ok(scan_candidates(clone_root, Some(git), signal).await),
            Err(error) if error.is::<BoxFsUnavailableError>() => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }
    async fn tracked_paths(&self, clone_root: &str, rel_paths: &[String], signal: Option<AbortSignal>) -> Result<IndexSet<String>> {
        tracked_paths(clone_root, rel_paths, Some(self.git(clone_root)?), signal).await
    }
}

/// The secret-files service's disk operations, each routed by its clone (or directory) path: the host helpers for host projects, the
/// box versions above for box projects. A box that is not usable reads as `unreadable`, refuses writes, and has no watches (the
/// reconcile pass re-arms them once it is back). `boxes` is asked at each call (`None`: every project is the host's).
pub fn box_aware_secret_file_io(boxes: Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>) -> BoxAwareSecretFileIo {
    let watched = boxes.clone();
    let identified = boxes.clone();
    BoxAwareSecretFileIo {
        files: Rc::new(BoxAwareFileOps(boxes)),
        watch: Rc::new(move |dir, on_change, on_error| match box_fs(&watched, dir)? {
            Some(fs) => watch_box_dir(&fs, dir, on_change, on_error),
            None => default_watch(dir, on_change, on_error),
        }),
        dir_identity: Rc::new(move |dir| {
            let boxes = identified.clone();
            Box::pin(async move {
                let Some(fs) = box_fs(&boxes, &dir).ok()? else { return default_dir_identity(&dir).await };
                let stats = fs.stat(&dir, ProjectFsStatOptions::default()).await.ok().flatten()?;
                if stats.kind != ProjectFsEntryKind::Dir {
                    return None;
                }
                // A box that reports no inode (Windows): one stable value, so the watch stays armed; a replaced directory is then
                // noticed by the reconcile pass instead.
                Some(stats.identity.unwrap_or_else(|| format!("box:{}", fs.box_id())))
            })
        }),
    }
}
