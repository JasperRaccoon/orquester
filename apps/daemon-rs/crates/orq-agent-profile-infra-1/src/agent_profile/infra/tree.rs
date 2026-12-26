//! Port of apps/daemon/src/agent-profile/infra/tree.ts
//!
//! Copying and moving files and directory trees without ever following a symlink inside them. Backups and the stash copy symlinks as
//! symlinks (the item comes back byte for byte); imports refuse or skip them (a cloned repo's link could point anywhere on the host).
use crate::agent_profile::errors::profile_errors;
use rt::LocalBoxFuture;
use rt::crypto::random_uuid;
use rt::fs::{self, MkdirOptions, RmOptions, Stats, constants};
use rt::path;

rt::string_enum! {
    /// What `lstat` says a path is; `other` is a socket, FIFO or device.
    pub enum PathKind { File = "file", Dir = "dir", Symlink = "symlink", Other = "other" }
}

/// What `lstat` says `path` is (a symlink is never followed), or `None` when nothing is there.
pub async fn path_kind(path: &str) -> rt::Result<Option<PathKind>> {
    match fs::lstat(path).await {
        Ok(st) => Ok(Some(kind_of(&st))),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn kind_of(st: &Stats) -> PathKind {
    match () {
        () if st.is_symbolic_link() => PathKind::Symlink,
        () if st.is_directory() => PathKind::Dir,
        () if st.is_file() => PathKind::File,
        () => PathKind::Other,
    }
}

/// ENOENT, or ENOTDIR (a path component is a file): both mean "nothing there".
pub fn is_missing(error: &rt::Error) -> bool {
    matches!(error.code(), Some("ENOENT" | "ENOTDIR"))
}

/// How a copy treats a symlink it meets inside the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymlinkPolicy {
    Preserve,
    Skip,
    Refuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyEntryOptions {
    pub symlinks: SymlinkPolicy,
    /// Follow `src` itself when it is a symlink (its contents are still never followed).
    pub follow_root: bool,
    /// fsync every copied file before it is considered done (a move across filesystems).
    pub fsync: bool,
}
impl CopyEntryOptions {
    /// `{ symlinks }`.
    pub const fn new(symlinks: SymlinkPolicy) -> Self {
        Self { symlinks, follow_root: false, fsync: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CopyResult {
    /// Paths relative to the source root that were left out: skipped symlinks, sockets, FIFOs, devices.
    pub skipped: Vec<String>,
}

/// Copies the file, directory or symlink at `src` to `dest`, which must not exist. Modes are kept; timestamps are not. Special files are
/// skipped. On a refused symlink it fails with `IMPORT_FAILED` and leaves whatever it had copied: [`copy_tree`] cleans up; internal
/// callers copy into a temp path.
pub async fn copy_entry(src: &str, dest: &str, options: CopyEntryOptions) -> rt::Result<CopyResult> {
    let mut result = CopyResult::default();
    let st = if options.follow_root { fs::stat(src).await? } else { fs::lstat(src).await? };
    copy_node(src, dest, "", st, options, &mut result).await?;
    Ok(result)
}

fn copy_node<'a>(
    src: &'a str,
    dest: &'a str,
    rel: &'a str,
    st: Stats,
    options: CopyEntryOptions,
    result: &'a mut CopyResult,
) -> LocalBoxFuture<'a, rt::Result<()>> {
    Box::pin(async move {
        let shown = if rel.is_empty() { path::basename(src) } else { rel.to_owned() };
        match kind_of(&st) {
            PathKind::Symlink => match options.symlinks {
                SymlinkPolicy::Preserve => fs::symlink(&fs::readlink(src).await?, dest).await?,
                SymlinkPolicy::Skip => result.skipped.push(shown),
                SymlinkPolicy::Refuse => {
                    return Err(profile_errors::import_failed(format!("\"{shown}\" is a symlink; symlinks are not imported.")).into());
                }
            },
            PathKind::Dir => {
                // Owner-writable while filling it: a 0555 source directory would refuse its own children.
                fs::mkdir(dest, MkdirOptions::new().mode(0o700)).await?;
                let mut names = fs::readdir(src).await?;
                rt::sort::sort(&mut names);
                for name in &names {
                    let child = path::join(&[src, name]);
                    let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                    let child_stat = fs::lstat(&child).await?;
                    copy_node(&child, &path::join(&[dest, name]), &child_rel, child_stat, options, result).await?;
                }
                fs::chmod(dest, st.mode & 0o777).await?;
            }
            PathKind::File => {
                fs::copy_file(src, dest, constants::COPYFILE_EXCL).await?;
                if options.fsync {
                    fsync_file(dest).await?;
                }
                fs::chmod(dest, st.mode & 0o777).await?;
            }
            PathKind::Other => result.skipped.push(shown),
        }
        Ok(())
    })
}

/// Best effort: a file the owner cannot read (mode 0200) is left to the kernel's own flush.
async fn fsync_file(path: &str) -> rt::Result<()> {
    let Ok(handle) = fs::open(path, "r").await else { return Ok(()) };
    let synced = handle.sync().await;
    handle.close().await?;
    synced
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyTreeOptions {
    pub refuse_symlinks: bool,
}

/// Copies a skill directory (or one file) from `src` to `dest` for an import or a copy between agents. `src` itself may be a symlink (the
/// host symlinks skill directories) and is followed; a symlink INSIDE it is refused (`IMPORT_FAILED`, nothing left at `dest`) or skipped
/// (listed in `skipped`), per `refuse_symlinks`. `dest` must not exist; its parent is created.
pub async fn copy_tree(src: &str, dest: &str, options: CopyTreeOptions) -> rt::Result<CopyResult> {
    fs::mkdir(&path::dirname(dest), MkdirOptions::RECURSIVE).await?;
    let symlinks = if options.refuse_symlinks { SymlinkPolicy::Refuse } else { SymlinkPolicy::Skip };
    let copied = copy_entry(src, dest, CopyEntryOptions { follow_root: true, ..CopyEntryOptions::new(symlinks) }).await;
    if copied.as_ref().is_err_and(|error| error.code() != Some("EEXIST")) {
        let _ = fs::rm(dest, RmOptions::RECURSIVE_FORCE).await;
    }
    copied
}

/// Moves `src` (a file, directory or symlink, never followed) to `dest`, which must not exist: a rename on the same filesystem; across
/// filesystems a copy into a temp sibling of `dest` (symlinks preserved, files fsynced), a rename into place, then the source removed.
pub async fn move_entry(src: &str, dest: &str) -> rt::Result<()> {
    match fs::rename(src, dest).await {
        Err(error) if error.code() == Some("EXDEV") => {}
        settled => return settled,
    }
    let tmp = path::join(&[&path::dirname(dest), &format!(".{}.{}.tmp", path::basename(dest), random_uuid())]);
    let moved = async {
        copy_entry(src, &tmp, CopyEntryOptions { fsync: true, ..CopyEntryOptions::new(SymlinkPolicy::Preserve) }).await?;
        fs::rename(&tmp, dest).await
    };
    if let Err(error) = moved.await {
        let _ = fs::rm(&tmp, RmOptions::RECURSIVE_FORCE).await;
        return Err(error);
    }
    fs::rm(src, RmOptions::RECURSIVE_FORCE).await
}
