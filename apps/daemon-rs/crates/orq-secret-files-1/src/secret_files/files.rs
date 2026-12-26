//! Port of apps/daemon/src/secret-files/files.ts
//!
//! Secret files on disk and their contents (spec §2, §3): path safety inside a clone, the gitignored-candidate scan,
//! reading/writing clone files, and the names-only compare / merge of KEY=VALUE files.
//!
//! Nothing here logs or returns secret values except [`read_clone_file`] (the content itself, host-only) and [`parse_env`]
//! (host-only, for compare/merge).
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{SecretFileCompare, SecretFileRefusal};
use rt::abort::AbortSignal;
use rt::fs::FileHandle;
use rt::json::{Map, Value};
use rt::{ErrorClass, LocalBoxFuture};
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

/// The errno codes met while resolving or reading a path that mean `unreadable`.
pub const UNREADABLE_CODES: &[&str] = &["EACCES", "EPERM", "EIO", "ENAMETOOLONG", "EOVERFLOW", "ENXIO"];

/// Read `rel_path` inside `clone_root` safely: refuse when the file or ANY parent directory inside the clone is a symlink, when it
/// resolves outside the clone (realpath), when it isn't a regular file, or when it's larger than `SECRET_FILE_MAX_BYTES`. The path
/// must already pass `secret_file_path_problem` (re-checked; a bad path is an error).
///
/// The file is opened with O_NOFOLLOW and the open handle must be the same inode the path walk saw, so a swap between the checks
/// and the read is caught (retried a few times, then `unreadable`).
pub async fn read_clone_file(clone_root: &str, rel_path: &str) -> rt::Result<CloneFileRead> {
    todo!()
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

/// Write `content` to `rel_path` inside `clone_root` atomically (temp file in the same directory, then rename), keeping `mode` when
/// given (else 0600). Refuses (a [`CloneFileError`]) for the same reasons [`read_clone_file`] would, and when the parent directory
/// doesn't exist — it never creates directories. An existing symlink at the target is refused, never followed.
pub async fn write_clone_file(clone_root: &str, rel_path: &str, content: &[u8], mode: Option<u32>, options: WriteCloneFileOptions) -> rt::Result<()> {
    todo!()
}

/// The message of a [`CloneFileError`] with `exists`.
pub const EXISTS_MESSAGE: &str = "A file appeared at that path; it was left as it is.";

/// The filesystem calls [`create_from`] makes that tests replace (to fail a write).
#[async_trait(?Send)]
pub trait CreateFromIo {
    async fn link(&self, existing_path: &str, new_path: &str) -> rt::Result<()>;
    /// Fill a file just created: its mode, its content, synced.
    async fn fill(&self, handle: &FileHandle, content: &[u8], file_mode: u32) -> rt::Result<()>;
}

/// Create `abs` from the synced temp file without replacing anything (see [`WriteCloneFileOptions::create_only`]). Without hard
/// links, an exclusive create: if filling it fails, the partial file it created is removed (that file only — never one that
/// replaced it meanwhile). `io`: the real filesystem when `None`.
pub async fn create_from(tmp: &str, abs: &str, content: &[u8], file_mode: u32, io: Option<Rc<dyn CreateFromIo>>) -> rt::Result<()> {
    todo!()
}

/// `git` on this host with an argument array (no shell), bounded output and time. The [`GitRunner`] itself, as TS's constant.
pub fn default_git_runner() -> GitRunner {
    todo!()
}

/// Conventional candidates in one clone: gitignored files named `.env` / `.env.*` (not templates —
/// `is_conventional_secret_file_name`), at any depth, via `git ls-files --others --ignored --exclude-standard -z` with glob
/// pathspecs. Git doesn't descend into nested repos/worktrees; anything inside an agent-tool folder or `node_modules`
/// (`is_in_secret_file_tool_folder`) is skipped too — a removed worktree's leftover files have no `.git` to stop git. Sorted,
/// `/`-separated relative paths. A clone where git fails → `[]`. `git`: [`default_git_runner`] when `None`.
pub async fn scan_candidates(clone_root: &str, git: Option<GitRunner>, signal: Option<AbortSignal>) -> Vec<String> {
    todo!()
}

/// The subset of `rel_paths` git TRACKS in this clone (`git ls-files -z -- <paths>`, each a `:(literal)` pathspec so glob
/// characters in names stay literal). Output is relative to `clone_root` (no `--full-name`), so it matches `rel_paths` even when
/// the clone root is below the repo's top level. A failing (or aborted) git is an error: "nothing tracked" can't be told from "git
/// didn't answer", and a caller must not write on a guess. `git`: [`default_git_runner`] when `None`.
pub async fn tracked_paths(clone_root: &str, rel_paths: &[String], git: Option<GitRunner>, signal: Option<AbortSignal>) -> rt::Result<IndexSet<String>> {
    todo!()
}

/// Parse dotenv-style KEY=VALUE text (an `export ` prefix, single/double quotes, `#` comments, blank lines; multi-line quoted
/// values are one value). `None` when the text isn't KEY=VALUE (any non-blank, non-comment line without a valid `KEY=`), or isn't
/// valid UTF-8. Keys keep their last assignment, at their first position.
///
/// Values: unquoted ones are trimmed and end at a `#` that starts the value or follows whitespace; `'…'` and `` `…` `` are literal;
/// `"…"` understands `\n \r \t \" \\` (any other backslash stays as written). After a closing quote only whitespace or a `#`
/// comment may follow.
pub fn parse_env(content: &[u8]) -> Option<IndexMap<String, String>> {
    todo!()
}

/// Names-only compare of `left` (a clone's copy) against `right` (the vault's): `env` when both parse, else `lines` (added/removed
/// line counts of a line diff), `missing` when a side is `None` (`left` first). Never includes values.
pub fn compare_contents(left: Option<&[u8]>, right: Option<&[u8]>) -> SecretFileCompare {
    todo!()
}

/// "Merge all" for env files: `primary`'s bytes unchanged, then every key it lacks appended as `KEY=value` (in first-seen order
/// across `others`) with the first value seen, quoted so a re-parse yields the same value. `None` when any input isn't KEY=VALUE.
pub fn merge_env_contents(primary: &[u8], others: &[Vec<u8>]) -> Option<Vec<u8>> {
    todo!()
}
