//! Port of apps/daemon/src/secret-files/files.ts
//!
//! Secret files on disk and their contents (spec §2, §3): path safety inside a clone, the gitignored-candidate scan,
//! reading/writing clone files, and the names-only compare / merge of KEY=VALUE files.
//!
//! Nothing here logs or returns secret values except [`read_clone_file`] (the content itself, host-only) and [`parse_env`]
//! (host-only, for compare/merge).
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    SECRET_FILE_MAX_BYTES, SecretFileCompare, SecretFileCompareKey, SecretFileCompareSide, SecretFileRefusal, SecretKeyChange,
    is_conventional_secret_file_name, is_in_secret_file_tool_folder, secret_file_path_problem,
};
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use rt::abort::AbortSignal;
use rt::buffer::TextDecoder;
use rt::fs::{self, FileHandle, Stats, constants as k};
use rt::json::{Map, Value};
use rt::process::{ExecFileOptions, exec_file};
use rt::{Error, ErrorClass, LocalBoxFuture, crypto, env, path, sort, str16};
use std::borrow::Cow;
use std::ops::Index;
use std::rc::Rc;

/// Runs git in a clone through the host or box transport: `(cwd, args, signal)`. Resolves stdout; rejects on a non-zero exit, and
/// when `signal` aborts (the child is killed: the daemon is shutting down).
pub type GitRunner = Rc<dyn Fn(String, Vec<String>, Option<AbortSignal>) -> LocalBoxFuture<'static, rt::Result<String>>>;

rt::string_enum! {
    /// A refusal that can be decided on disk (`tracked` needs git — see [`tracked_paths`]).
    pub enum CloneFileRefusal {
        Symlink = "symlink",
        Outside = "outside",
        NotAFile = "not-a-file",
        TooLarge = "too-large",
        Unreadable = "unreadable",
    }
}
impl From<CloneFileRefusal> for SecretFileRefusal {
    fn from(refusal: CloneFileRefusal) -> Self {
        match refusal {
            CloneFileRefusal::Symlink => Self::Symlink,
            CloneFileRefusal::Outside => Self::Outside,
            CloneFileRefusal::NotAFile => Self::NotAFile,
            CloneFileRefusal::TooLarge => Self::TooLarge,
            CloneFileRefusal::Unreadable => Self::Unreadable,
        }
    }
}

/// What [`read_clone_file`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum CloneFileRead {
    File {
        content: Vec<u8>,
        /// Permission bits (`& 0o777`).
        mode: u32,
        mtime_ms: f64,
    },
    /// No file; `parent_exists` says whether its directory exists in the clone.
    Missing { parent_exists: bool },
    Refused { refusal: CloneFileRefusal },
}

/// The constructor argument of [`CloneFileError`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloneFileErrorDetail {
    pub refusal: Option<CloneFileRefusal>,
    pub parent_missing: bool,
    pub exists: bool,
}

/// What [`write_clone_file`] throws when it won't write: `refusal` for the [`read_clone_file`] refusals, `parent_missing` when
/// the parent directory doesn't exist (it never creates directories). The message never quotes content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneFileError {
    pub message: String,
    pub refusal: Option<CloneFileRefusal>,
    pub parent_missing: bool,
    /// A `create_only` write found a file already there (nothing was written).
    pub exists: bool,
}
impl CloneFileError {
    pub fn new(message: impl Into<String>, detail: CloneFileErrorDetail) -> Self {
        let CloneFileErrorDetail { refusal, parent_missing, exists } = detail;
        Self { message: message.into(), refusal, parent_missing, exists }
    }
    /// `new CloneFileError(message, { refusal })`.
    pub fn refused(message: impl Into<String>, refusal: CloneFileRefusal) -> Self {
        Self::new(message, CloneFileErrorDetail { refusal: Some(refusal), ..Default::default() })
    }
    /// `new CloneFileError(message, { parentMissing: true })`.
    pub fn parent_missing(message: impl Into<String>) -> Self {
        Self::new(message, CloneFileErrorDetail { parent_missing: true, ..Default::default() })
    }
    /// `new CloneFileError(message, { exists: true })`.
    pub fn exists(message: impl Into<String>) -> Self {
        Self::new(message, CloneFileErrorDetail { exists: true, ..Default::default() })
    }
}
impl ErrorClass for CloneFileError {
    fn name(&self) -> Cow<'static, str> {
        "CloneFileError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        if let Some(refusal) = self.refusal {
            props.insert("refusal".into(), refusal.as_str().into());
        }
        if self.parent_missing {
            props.insert("parentMissing".into(), true.into());
        }
        if self.exists {
            props.insert("exists".into(), true.into());
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["refusal", "parentMissing", "exists", "name"]
    }
}

/// The last argument of [`write_clone_file`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteCloneFileOptions {
    /// Never replace anything: the file is created only if nothing is at the path when it lands (a hard link of the synced temp
    /// file, so it appears whole); otherwise a [`CloneFileError`] with `exists` and nothing written. For automatic copies into a
    /// clone that had no file.
    pub create_only: bool,
    /// The directory the clone root's realpath must stay inside (the workspaces root), checked as part of the write; outside →
    /// refused `outside`.
    pub contained_in: Option<String>,
}

// Path safety

/// How many times a read retries when the file is swapped between lstat and open.
const READ_ATTEMPTS: usize = 3;

enum Inspected {
    File { abs: String, parent_abs: String, root_real: String, stats: Stats },
    Missing { parent_exists: bool, abs: String, parent_abs: String, root_real: String },
    Refused(CloneFileRefusal),
}

/// The errno codes met while resolving or reading a path that mean `unreadable`.
pub const UNREADABLE_CODES: &[&str] = &["EACCES", "EPERM", "EIO", "ENAMETOOLONG", "EOVERFLOW", "ENXIO"];

enum PathProblem {
    Missing,
    Refused(CloneFileRefusal),
}

/// Map an fs error met while resolving a path to a result, or rethrow it.
fn classify_path_error(error: Error) -> rt::Result<PathProblem> {
    match error.code() {
        Some("ENOENT" | "ENOTDIR") => Ok(PathProblem::Missing),
        Some("ELOOP") => Ok(PathProblem::Refused(CloneFileRefusal::Symlink)),
        Some(code) if UNREADABLE_CODES.contains(&code) => Ok(PathProblem::Refused(CloneFileRefusal::Unreadable)),
        _ => Err(error),
    }
}

fn is_inside(root_real: &str, candidate: &str) -> bool {
    if root_real.ends_with('/') { candidate.starts_with(root_real) } else { candidate.starts_with(&format!("{root_real}/")) }
}

fn assert_path(rel_path: &str) -> rt::Result<Vec<&str>> {
    match secret_file_path_problem(rel_path) {
        Some(problem) => Err(Error::new(format!("Invalid secret file path: {problem}"))),
        None => Ok(rel_path.split('/').collect()),
    }
}

/// Resolve `rel_path` component by component from the clone's real root with lstat: no symlink anywhere below the root, every
/// parent a real directory, the final entry a regular file (or absent) whose realpath stays inside.
///
/// A parent directory below the root that holds a `.git` entry (a nested repository, submodule or linked worktree) is another
/// repository's ground: the path is refused as `outside` (`SecretFileRefusal` has no separate value for it).
async fn inspect(clone_root: &str, rel_path: &str) -> rt::Result<Inspected> {
    let segments = assert_path(rel_path)?;
    let root_real = match fs::realpath(clone_root).await {
        Ok(real) => real,
        Err(error) => {
            return Ok(match classify_path_error(error)? {
                PathProblem::Missing => {
                    Inspected::Missing { parent_exists: false, abs: String::new(), parent_abs: String::new(), root_real: String::new() }
                }
                PathProblem::Refused(refusal) => Inspected::Refused(refusal),
            });
        }
    };
    let (name, parents) = segments.split_last().map_or(("", &[][..]), |(name, parents)| (*name, parents));
    let no_parent = |parent_abs: String| Inspected::Missing {
        parent_exists: false,
        abs: path::join(&[&root_real, rel_path]),
        parent_abs,
        root_real: root_real.clone(),
    };
    let mut parent_abs = root_real.clone();
    for segment in parents {
        let next = path::join(&[&parent_abs, segment]);
        let stats = match fs::lstat(&next).await {
            Ok(stats) => stats,
            Err(error) => {
                return Ok(match classify_path_error(error)? {
                    PathProblem::Missing => no_parent(next),
                    PathProblem::Refused(refusal) => Inspected::Refused(refusal),
                });
            }
        };
        if stats.is_symbolic_link() {
            return Ok(Inspected::Refused(CloneFileRefusal::Symlink));
        }
        // A parent that is a regular file (or anything else) can't hold the file.
        if !stats.is_directory() {
            return Ok(no_parent(next));
        }
        match fs::lstat(&path::join(&[&next, ".git"])).await {
            Ok(_) => return Ok(Inspected::Refused(CloneFileRefusal::Outside)),
            Err(error) => {
                if let PathProblem::Refused(refusal) = classify_path_error(error)? {
                    return Ok(Inspected::Refused(refusal));
                }
            }
        }
        parent_abs = next;
    }
    let abs = path::join(&[&parent_abs, name]);
    let stats = match fs::lstat(&abs).await {
        Ok(stats) => stats,
        Err(error) => {
            return Ok(match classify_path_error(error)? {
                PathProblem::Missing => Inspected::Missing { parent_exists: true, abs, parent_abs, root_real },
                PathProblem::Refused(refusal) => Inspected::Refused(refusal),
            });
        }
    };
    if stats.is_symbolic_link() {
        return Ok(Inspected::Refused(CloneFileRefusal::Symlink));
    }
    if !stats.is_file() {
        return Ok(Inspected::Refused(CloneFileRefusal::NotAFile));
    }
    let real = match fs::realpath(&abs).await {
        Ok(real) => real,
        Err(error) => {
            return Ok(match classify_path_error(error)? {
                // Vanished between lstat and realpath: report what is there now.
                PathProblem::Missing => Inspected::Missing { parent_exists: true, abs, parent_abs, root_real },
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

// Read / write

/// Read `rel_path` inside `clone_root` safely: refuse when the file or ANY parent directory inside the clone is a symlink, when it
/// resolves outside the clone (realpath), when it isn't a regular file, or when it's larger than `SECRET_FILE_MAX_BYTES`. The path
/// must already pass `secret_file_path_problem` (re-checked; a bad path is an error).
///
/// The file is opened with O_NOFOLLOW and the open handle must be the same inode the path walk saw, so a swap between the checks
/// and the read is caught (retried a few times, then `unreadable`).
pub async fn read_clone_file(clone_root: &str, rel_path: &str) -> rt::Result<CloneFileRead> {
    for _ in 0..READ_ATTEMPTS {
        let (abs, stats) = match inspect(clone_root, rel_path).await? {
            Inspected::Missing { parent_exists, .. } => return Ok(CloneFileRead::Missing { parent_exists }),
            Inspected::Refused(refusal) => return Ok(CloneFileRead::Refused { refusal }),
            Inspected::File { abs, stats, .. } => (abs, stats),
        };
        if let Some(result) = read_opened(&abs, &stats).await? {
            return Ok(result);
        }
    }
    Ok(CloneFileRead::Refused { refusal: CloneFileRefusal::Unreadable })
}

/// `None`: changed since the walk.
async fn read_opened(abs: &str, expected: &Stats) -> rt::Result<Option<CloneFileRead>> {
    let failed = |error: Error| {
        Ok(match classify_path_error(error)? {
            PathProblem::Missing => None,
            PathProblem::Refused(refusal) => Some(CloneFileRead::Refused { refusal }),
        })
    };
    // O_NONBLOCK: a FIFO swapped in after the lstat must not hang the open.
    let handle = match fs::open(abs, k::O_RDONLY | k::O_NOFOLLOW | k::O_NONBLOCK).await {
        Ok(handle) => handle,
        Err(error) => return failed(error),
    };
    let result = read_handle(&handle, expected).await.or_else(failed);
    let _ = handle.close().await;
    result
}

async fn read_handle(handle: &FileHandle, expected: &Stats) -> rt::Result<Option<CloneFileRead>> {
    let stats = handle.stat().await?;
    if stats.ino != expected.ino || stats.dev != expected.dev {
        return Ok(None);
    }
    if !stats.is_file() {
        return Ok(Some(CloneFileRead::Refused { refusal: CloneFileRefusal::NotAFile }));
    }
    if stats.size > SECRET_FILE_MAX_BYTES as i64 {
        return Ok(Some(CloneFileRead::Refused { refusal: CloneFileRefusal::TooLarge }));
    }
    // Read at most MAX + 1 bytes whatever the size said: a file growing under us is still capped.
    let mut content: Vec<u8> = vec![];
    let mut chunk_size = (stats.size as usize).min(SECRET_FILE_MAX_BYTES) + 1;
    while content.len() <= SECRET_FILE_MAX_BYTES {
        let length = chunk_size.min(SECRET_FILE_MAX_BYTES + 1 - content.len());
        let chunk = handle.read_up_to(length, Some(content.len() as i64)).await?;
        if chunk.is_empty() {
            break;
        }
        content.extend_from_slice(&chunk);
        chunk_size = 64 * 1024;
    }
    if content.len() > SECRET_FILE_MAX_BYTES {
        return Ok(Some(CloneFileRead::Refused { refusal: CloneFileRefusal::TooLarge }));
    }
    Ok(Some(CloneFileRead::File { content, mode: (stats.mode & 0o777) as u32, mtime_ms: stats.mtime_ms() }))
}

/// The type of [`REFUSAL_MESSAGES`].
pub struct RefusalMessages(());
/// `REFUSAL_MESSAGES[refusal]`: what the user reads.
pub static REFUSAL_MESSAGES: RefusalMessages = RefusalMessages(());
impl Index<CloneFileRefusal> for RefusalMessages {
    type Output = str;
    fn index(&self, refusal: CloneFileRefusal) -> &str {
        match refusal {
            CloneFileRefusal::Symlink => "The file or one of its folders is a symbolic link.",
            CloneFileRefusal::Outside => "The file resolves outside the project folder.",
            CloneFileRefusal::NotAFile => "The path is not a regular file.",
            CloneFileRefusal::TooLarge => "The file is larger than the secret file limit.",
            CloneFileRefusal::Unreadable => "The file can't be read.",
        }
    }
}

/// `new CloneFileError(REFUSAL_MESSAGES[refusal], { refusal })`.
fn refused(refusal: CloneFileRefusal) -> CloneFileError {
    CloneFileError::refused(&REFUSAL_MESSAGES[refusal], refusal)
}
const PARENT_MISSING_MESSAGE: &str = "The file's folder doesn't exist in this project.";

/// Write `content` to `rel_path` inside `clone_root` atomically (temp file in the same directory, then rename), keeping `mode` when
/// given (else 0600). Refuses (a [`CloneFileError`]) for the same reasons [`read_clone_file`] would, and when the parent directory
/// doesn't exist — it never creates directories. An existing symlink at the target is refused, never followed.
pub async fn write_clone_file(clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> rt::Result<()> {
    if content.len() > SECRET_FILE_MAX_BYTES {
        return Err(refused(CloneFileRefusal::TooLarge).into());
    }
    let (abs, parent_abs, root_real, is_file) = match inspect(clone_root, rel_path).await? {
        Inspected::Refused(refusal) => return Err(refused(refusal).into()),
        Inspected::Missing { parent_exists: false, .. } => return Err(CloneFileError::parent_missing(PARENT_MISSING_MESSAGE).into()),
        Inspected::Missing { abs, parent_abs, root_real, .. } => (abs, parent_abs, root_real, false),
        Inspected::File { abs, parent_abs, root_real, .. } => (abs, parent_abs, root_real, true),
    };
    // The clone root itself (its realpath) must sit inside the workspaces root.
    if let Some(contained_in) = &options.contained_in
        && assert_inside_fs_root(contained_in, &root_real).await.is_err()
    {
        return Err(refused(CloneFileRefusal::Outside).into());
    }
    if options.create_only && is_file {
        return Err(CloneFileError::exists(EXISTS_MESSAGE).into());
    }
    let file_mode = mode.unwrap_or(0o600) & 0o777;
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let tmp = path::join(&[&parent_abs, &format!(".{name}.{}.orq-tmp", crypto::random_hex(8))]);
    let mut created = false;
    if let Err(error) = land(&tmp, &abs, &root_real, content, file_mode, options.create_only, &mut created).await {
        if created {
            let _ = fs::unlink(&tmp).await;
        }
        if error.is::<CloneFileError>() {
            return Err(error);
        }
        return Err(match error.code() {
            Some("ELOOP") => refused(CloneFileRefusal::Symlink).into(),
            Some("ENOENT" | "ENOTDIR") => CloneFileError::parent_missing(PARENT_MISSING_MESSAGE).into(),
            _ => error,
        });
    }
    sync_dir(&parent_abs).await;
    Ok(())
}

/// The `try` of [`write_clone_file`]: the temp file, then the link or rename. `created`: the temp file is there to remove.
async fn land(tmp: &str, abs: &str, root_real: &str, content: &[u8], file_mode: u32, create_only: bool, created: &mut bool) -> rt::Result<()> {
    let handle = fs::open_with_mode(tmp, k::O_WRONLY | k::O_CREAT | k::O_EXCL | k::O_NOFOLLOW, file_mode.into()).await?;
    *created = true;
    let filled = fill(&handle, content, file_mode).await;
    handle.close().await?;
    filled?;
    // A parent swapped for a symlink after the walk would have put the temp file elsewhere.
    let tmp_real = fs::realpath(tmp).await?;
    if tmp_real != tmp || !is_inside(root_real, &tmp_real) {
        return Err(refused(CloneFileRefusal::Symlink).into());
    }
    if create_only {
        // link() never replaces: whatever appeared at the path since the walk (a file the user just created, a symlink) makes
        // it fail with EEXIST, and the temp file is dropped.
        create_from(tmp, abs, content, file_mode, None).await?;
        let _ = fs::unlink(tmp).await;
        *created = false;
        return Ok(());
    }
    // Re-check the target right before the rename (rename replaces a link, never follows it).
    let again = match fs::lstat(abs).await {
        Ok(stats) => Some(stats),
        Err(error) if error.code() == Some("ENOENT") => None,
        Err(error) => return Err(error),
    };
    if again.is_some_and(|stats| stats.is_symbolic_link()) {
        return Err(refused(CloneFileRefusal::Symlink).into());
    }
    if again.is_some_and(|stats| !stats.is_file()) {
        return Err(refused(CloneFileRefusal::NotAFile).into());
    }
    fs::rename(tmp, abs).await?;
    *created = false;
    Ok(())
}

/// The umask may have narrowed the create mode, so it is set again.
async fn fill(handle: &FileHandle, content: &[u8], file_mode: u32) -> rt::Result<()> {
    handle.chmod(file_mode.into()).await?;
    handle.write_file(content).await?;
    handle.sync().await
}

/// The message of a [`CloneFileError`] with `exists`.
pub const EXISTS_MESSAGE: &str = "A file appeared at that path; it was left as it is.";

/// link() failures that mean the filesystem has no hard links (then an O_EXCL create is the fallback).
const NO_LINK_CODES: &[&str] = &["EPERM", "ENOTSUP", "EOPNOTSUPP", "ENOSYS", "EXDEV", "EMLINK"];

/// The filesystem calls [`create_from`] makes that tests replace (to fail a write).
#[async_trait(?Send)]
pub trait CreateFromIo {
    async fn link(&self, existing_path: &str, new_path: &str) -> rt::Result<()>;
    /// Fill a file just created: its mode, its content, synced.
    async fn fill(&self, handle: &FileHandle, content: &[u8], file_mode: u32) -> rt::Result<()>;
}

struct RealCreateFromIo;
#[async_trait(?Send)]
impl CreateFromIo for RealCreateFromIo {
    async fn link(&self, existing_path: &str, new_path: &str) -> rt::Result<()> {
        fs::link(existing_path, new_path).await
    }
    async fn fill(&self, handle: &FileHandle, content: &[u8], file_mode: u32) -> rt::Result<()> {
        fill(handle, content, file_mode).await
    }
}

/// Create `abs` from the synced temp file without replacing anything (see [`WriteCloneFileOptions::create_only`]). Without hard
/// links, an exclusive create: if filling it fails, the partial file it created is removed (that file only — never one that
/// replaced it meanwhile). `io`: the real filesystem when `None`.
pub async fn create_from(tmp: &str, abs: &str, content: &[u8], file_mode: u32, io: Option<Rc<dyn CreateFromIo>>) -> rt::Result<()> {
    let io = io.unwrap_or_else(|| Rc::new(RealCreateFromIo));
    let exists = || Err(CloneFileError::exists(EXISTS_MESSAGE).into());
    match io.link(tmp, abs).await {
        Ok(()) => return Ok(()),
        Err(error) if error.code() == Some("EEXIST") => return exists(),
        Err(error) if !NO_LINK_CODES.contains(&error.code().unwrap_or_default()) => return Err(error),
        Err(_) => {}
    }
    // No hard links here: an exclusive create still never replaces (the content lands non-atomically).
    let handle = match fs::open_with_mode(abs, k::O_WRONLY | k::O_CREAT | k::O_EXCL | k::O_NOFOLLOW, file_mode.into()).await {
        Ok(handle) => handle,
        Err(error) if error.code() == Some("EEXIST") => return exists(),
        Err(error) => return Err(error),
    };
    let created = handle.stat().await;
    let filled = match &created {
        Ok(_) => io.fill(&handle, content, file_mode).await,
        Err(error) => Err(error.clone()),
    };
    // A failing close wins over what failed before it, as a throwing `finally` does.
    if let Err(error) = handle.close().await.and(filled) {
        if let (Ok(created), Ok(there)) = (created, fs::lstat(abs).await)
            && there.dev == created.dev
            && there.ino == created.ino
        {
            let _ = fs::unlink(abs).await;
        }
        return Err(error);
    }
    Ok(())
}

/// Durability of a rename / link itself; best effort (not every platform can fsync a directory).
async fn sync_dir(dir_abs: &str) {
    if let Ok(dir) = fs::open(dir_abs, k::O_RDONLY).await {
        let _ = dir.sync().await;
        let _ = dir.close().await;
    }
}

// Git

/// `git` on this host with an argument array (no shell), bounded output and time. The [`GitRunner`] itself, as TS's constant.
pub fn default_git_runner() -> GitRunner {
    Rc::new(|cwd, args, signal| {
        let mut env = env::all();
        env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
        env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        let options = ExecFileOptions {
            cwd: Some(cwd),
            signal,
            max_buffer: Some(32 * 1024 * 1024),
            timeout: 30_000,
            env: Some(env),
            ..Default::default()
        };
        let running = exec_file("git", &args, options);
        Box::pin(async move { Ok(running.await?.stdout) })
    })
}

/// In glob magic a leading `**/` also matches zero directories, so these cover the root `.env` too (checked on git 2.43).
const CANDIDATE_PATHSPECS: [&str; 2] = [":(glob)**/.env", ":(glob)**/.env.*"];

/// Conventional candidates in one clone: gitignored files named `.env` / `.env.*` (not templates —
/// `is_conventional_secret_file_name`), at any depth, via `git ls-files --others --ignored --exclude-standard -z` with glob
/// pathspecs. Git doesn't descend into nested repos/worktrees; anything inside an agent-tool folder or `node_modules`
/// (`is_in_secret_file_tool_folder`) is skipped too — a removed worktree's leftover files have no `.git` to stop git. Sorted,
/// `/`-separated relative paths. A clone where git fails → `[]`. `git`: [`default_git_runner`] when `None`.
pub async fn scan_candidates(clone_root: &str, git: Option<GitRunner>, signal: Option<AbortSignal>) -> Vec<String> {
    let git = git.unwrap_or_else(default_git_runner);
    let args = ["ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--"].into_iter().chain(CANDIDATE_PATHSPECS);
    let Ok(stdout) = git(clone_root.into(), args.map(Into::into).collect(), signal).await else { return vec![] };
    let mut found = IndexSet::new();
    for entry in stdout.split('\0') {
        // Nested repositories come back as `dir/`; they are not files.
        if entry.is_empty() || entry.ends_with('/') {
            continue;
        }
        if secret_file_path_problem(entry).is_some() {
            continue;
        }
        // Agent-tool folders (`.claude/worktrees/…`, even a leftover with no `.git` that git walks like any ignored folder)
        // and node_modules.
        if is_in_secret_file_tool_folder(entry) {
            continue;
        }
        if !is_conventional_secret_file_name(entry.rsplit('/').next().unwrap_or(entry)) {
            continue;
        }
        found.insert(entry.to_string());
    }
    let mut found: Vec<String> = found.into_iter().collect();
    sort::sort(&mut found);
    found
}

/// The subset of `rel_paths` git TRACKS in this clone (`git ls-files -z -- <paths>`, each a `:(literal)` pathspec so glob
/// characters in names stay literal). Output is relative to `clone_root` (no `--full-name`), so it matches `rel_paths` even when
/// the clone root is below the repo's top level. A failing (or aborted) git is an error: "nothing tracked" can't be told from "git
/// didn't answer", and a caller must not write on a guess. `git`: [`default_git_runner`] when `None`.
pub async fn tracked_paths(clone_root: &str, rel_paths: &[String], git: Option<GitRunner>, signal: Option<AbortSignal>) -> rt::Result<IndexSet<String>> {
    let mut tracked = IndexSet::new();
    if rel_paths.is_empty() {
        return Ok(tracked);
    }
    let git = git.unwrap_or_else(default_git_runner);
    let wanted: IndexSet<&str> = rel_paths.iter().map(String::as_str).collect();
    let args = ["ls-files", "-z", "--"].into_iter().map(String::from).chain(wanted.iter().map(|path| format!(":(literal){path}")));
    let stdout = git(clone_root.into(), args.collect(), signal).await?;
    for entry in stdout.split('\0') {
        // A directory path lists the files under it; only exact matches count.
        if !entry.is_empty() && wanted.contains(entry) {
            tracked.insert(entry.to_string());
        }
    }
    Ok(tracked)
}

// Env parsing (hand scanner: linear on any input, no regex over the text). It works on bytes: every character it looks for is
// ASCII, so every cut falls between characters.

fn is_key_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_key_char(c: u8) -> bool {
    is_key_start(c) || c.is_ascii_digit() || c == b'.' || c == b'-'
}

fn is_blank(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r')
}

/// The first index from `from` whose byte is not `wanted` (the length at the end).
fn skip(text: &str, from: usize, wanted: impl Fn(u8) -> bool) -> usize {
    let bytes = text.as_bytes();
    (from..bytes.len()).find(|&i| !wanted(bytes[i])).unwrap_or(bytes.len())
}

/// Parse dotenv-style KEY=VALUE text (an `export ` prefix, single/double quotes, `#` comments, blank lines; multi-line quoted
/// values are one value). `None` when the text isn't KEY=VALUE (any non-blank, non-comment line without a valid `KEY=`), or isn't
/// valid UTF-8. Keys keep their last assignment, at their first position.
///
/// Values: unquoted ones are trimmed and end at a `#` that starts the value or follows whitespace; `'…'` and `` `…` `` are literal;
/// `"…"` understands `\n \r \t \" \\` (any other backslash stays as written). After a closing quote only whitespace or a `#`
/// comment may follow.
pub fn parse_env(content: &[u8]) -> Option<IndexMap<String, String>> {
    let text = TextDecoder::fatal().decode(content).ok()?;
    let at = |i: usize| text.as_bytes().get(i).copied();
    let space_or_tab = |c: u8| c == b' ' || c == b'\t';
    let mut out = IndexMap::new();
    let mut i = 0;
    loop {
        // Line start: skip indentation.
        i = skip(&text, i, is_blank);
        match at(i) {
            None => break,
            Some(b'\n') => {
                i += 1;
                continue;
            }
            Some(b'#') => {
                i = skip(&text, i, |c| c != b'\n');
                continue;
            }
            Some(_) => {}
        }
        // Optional `export ` prefix (`export=1` is a key named export).
        if text.as_bytes()[i..].starts_with(b"export") && at(i + 6).is_some_and(space_or_tab) {
            let j = skip(&text, i + 6, space_or_tab);
            // `export = 1` assigns a key named export.
            if at(j).is_some_and(|c| c != b'=') {
                i = j;
            }
        }
        // Key.
        let key_start = i;
        if !at(i).is_some_and(is_key_start) {
            return None;
        }
        i = skip(&text, i + 1, is_key_char);
        let key = &text[key_start..i];
        i = skip(&text, i, space_or_tab);
        if at(i) != Some(b'=') {
            return None;
        }
        i = skip(&text, i + 1, space_or_tab);
        // Value.
        let value = match at(i) {
            Some(quote @ (b'\'' | b'`')) => {
                let close = i + 1 + text[i + 1..].find(quote as char)?;
                let value = text[i + 1..close].to_string();
                i = after_quoted(&text, close + 1)?;
                value
            }
            Some(b'"') => {
                let mut value = String::new();
                let mut run_start = i + 1;
                let mut j = i + 1;
                loop {
                    match at(j)? {
                        b'"' => break,
                        b'\\' if at(j + 1).is_some() => {
                            value.push_str(&text[run_start..j]);
                            run_start = j + 2;
                            match at(j + 1) {
                                Some(b'n') => value.push('\n'),
                                Some(b'r') => value.push('\r'),
                                Some(b't') => value.push('\t'),
                                Some(b'"') => value.push('"'),
                                Some(b'\\') => value.push('\\'),
                                // Stays as written: the backslash here, the character with the next run.
                                _ => {
                                    value.push('\\');
                                    run_start = j + 1;
                                }
                            }
                            j += 2;
                        }
                        _ => j += 1,
                    }
                }
                value.push_str(&text[run_start..j]);
                i = after_quoted(&text, j + 1)?;
                value
            }
            _ => {
                // Unquoted: to the end of the line, cut at a `#` that starts the value or follows whitespace.
                let end = skip(&text, i, |c| c != b'\n');
                let bytes = text.as_bytes();
                let cut = (i..end).find(|&j| bytes[j] == b'#' && (j == i || is_blank(bytes[j - 1]))).unwrap_or(end);
                let value = str16::trim(&text[i..cut]).to_string();
                i = end;
                value
            }
        };
        // A reassigned key keeps its first position and takes the last value.
        out.insert(key.to_string(), value);
    }
    Some(out)
}

/// After a closing quote: blanks, then end of line / text or a `#` comment. The index of the line end, or `None`.
fn after_quoted(text: &str, from: usize) -> Option<usize> {
    let i = skip(text, from, is_blank);
    match text.as_bytes().get(i) {
        None | Some(b'\n') => Some(i),
        Some(b'#') => Some(skip(text, i, |c| c != b'\n')),
        Some(_) => None,
    }
}

// Compare (names only)

/// Above this many lines on either side (after trimming the common ends), lines are compared as multisets.
const DIFF_MAX_LINES: usize = 5000;
/// Work budget for the Myers pass (snake steps + diagonals); past it, fall back to multisets.
const DIFF_MAX_WORK: i64 = 5_000_000;

fn split_lines(content: &[u8]) -> Vec<String> {
    if content.is_empty() {
        return vec![];
    }
    let text = TextDecoder::new().decode(content).unwrap_or_default();
    let mut lines: Vec<String> = text.split('\n').map(Into::into).collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Line counts of a diff from `a` (left) to `b` (right): `added` = lines only in `a`, `removed` = lines only in `b`. Exact (LCS
/// via Myers) when the differing middle is small enough; otherwise an order-blind multiset count, which never takes more than
/// linear time.
fn line_diff_counts(a: &[String], b: &[String]) -> (i64, i64) {
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    let end = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return (n as i64, m as i64);
    }
    // Lines → small integers, so the inner loop compares numbers.
    let mut ids: IndexSet<&str> = IndexSet::new();
    let x: Vec<usize> = a.iter().map(|line| ids.insert_full(line).0).collect();
    let y: Vec<usize> = b.iter().map(|line| ids.insert_full(line).0).collect();
    if n <= DIFF_MAX_LINES
        && m <= DIFF_MAX_LINES
        && let Some(d) = myers_distance(&x, &y, DIFF_MAX_WORK)
    {
        let lcs = (n + m - d) / 2;
        return ((n - lcs) as i64, (m - lcs) as i64);
    }
    multiset_counts(&x, &y, ids.len())
}

/// Shortest edit distance (inserts + deletes), or `None` when it would cost more than `budget` steps.
fn myers_distance(a: &[usize], b: &[usize], budget: i64) -> Option<usize> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = n + m;
    let index = |k: isize| (max + 1 + k) as usize;
    let mut v = vec![0isize; (2 * max + 3) as usize];
    let mut work = 0;
    for d in 0..=max {
        for k in (-d..=d).step_by(2) {
            let (below, above) = (v[index(k - 1)], v[index(k + 1)]);
            let mut x = if k == -d || (k != d && below < above) { above } else { below + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
                work += 1;
            }
            v[index(k)] = x;
            if x >= n && y >= m {
                return Some(d as usize);
            }
            work += 1;
        }
        if work > budget {
            return None;
        }
    }
    Some(max as usize)
}

fn multiset_counts(a: &[usize], b: &[usize], distinct: usize) -> (i64, i64) {
    let mut balance = vec![0i64; distinct];
    a.iter().for_each(|&id| balance[id] += 1);
    b.iter().for_each(|&id| balance[id] -= 1);
    let added = balance.iter().filter(|count| **count > 0).sum();
    let removed = -balance.iter().filter(|count| **count < 0).sum::<i64>();
    (added, removed)
}

/// Names-only compare of `left` (a clone's copy) against `right` (the vault's): `env` when both parse, else `lines` (added/removed
/// line counts of a line diff), `missing` when a side is `None` (`left` first). Never includes values.
pub fn compare_contents(left: Option<&[u8]>, right: Option<&[u8]>) -> SecretFileCompare {
    let Some(left) = left else { return SecretFileCompare::Missing { side: SecretFileCompareSide::Left } };
    let Some(right) = right else { return SecretFileCompare::Missing { side: SecretFileCompareSide::Right } };
    if let Some(left_env) = parse_env(left)
        && let Some(right_env) = parse_env(right)
    {
        let keys: IndexSet<&String> = left_env.keys().chain(right_env.keys()).collect();
        let mut keys: Vec<&String> = keys.into_iter().collect();
        sort::sort(&mut keys);
        let compared = keys.into_iter().map(|key| {
            let change = match (left_env.get(key), right_env.get(key)) {
                (_, None) => SecretKeyChange::Added,
                (None, _) => SecretKeyChange::Removed,
                (left, right) if left == right => SecretKeyChange::Same,
                _ => SecretKeyChange::Changed,
            };
            SecretFileCompareKey { key: key.clone(), change }
        });
        return SecretFileCompare::Env { keys: compared.collect() };
    }
    let (lines_added, lines_removed) = line_diff_counts(&split_lines(left), &split_lines(right));
    SecretFileCompare::Lines { lines_added, lines_removed }
}

// Merge

/// Values written as-is: nothing a parse would trim, cut at `#`, or read as a quote.
fn is_plain_value_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"_-./:@%+,=".contains(&c)
}

/// A value in a form `parse_env` reads back exactly, as portable as the value allows:
/// - as-is when every character is plain;
/// - else `'…'` when it has no `'` and no line break: literal for every dotenv reader and the shell (no escapes, no `$`
///   expansion);
/// - else `"…"`, escaping only what this value needs: line breaks as `\n` / `\r` (widely understood), and `\` / `"` as `\\` /
///   `\"`. Those two are NOT read alike by every tool (some keep the backslash), so they are only used when the value holds a `'`
///   or a line break AND a backslash or double quote. Inside `"…"` some tools also expand `$VAR`.
fn format_env_value(value: &str) -> String {
    if value.bytes().all(is_plain_value_char) {
        return value.into();
    }
    if !value.contains(['\'', '\n', '\r']) {
        return format!("'{value}'");
    }
    let mut out = String::from('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// "Merge all" for env files: `primary`'s bytes unchanged, then every key it lacks appended as `KEY=value` (in first-seen order
/// across `others`) with the first value seen, quoted so a re-parse yields the same value. `None` when any input isn't KEY=VALUE.
pub fn merge_env_contents(primary: &[u8], others: &[Vec<u8>]) -> Option<Vec<u8>> {
    let primary_env = parse_env(primary)?;
    let mut additions: IndexMap<String, String> = IndexMap::new();
    for other in others {
        for (key, value) in parse_env(other)? {
            if !primary_env.contains_key(&key) {
                additions.entry(key).or_insert(value);
            }
        }
    }
    let mut out = primary.to_vec();
    if additions.is_empty() {
        return Some(out);
    }
    if out.last().is_some_and(|last| *last != b'\n') {
        out.push(b'\n');
    }
    for (key, value) in additions {
        out.extend_from_slice(format!("{key}={}\n", format_env_value(&value)).as_bytes());
    }
    Some(out)
}

#[cfg(test)]
#[path = "files_test.rs"]
mod files_test;
