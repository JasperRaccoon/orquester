//! Port of apps/daemon/src/agent-profile/infra/tree.ts
//!
//! Copying and moving files and directory trees without ever following a symlink inside them. Backups and the stash copy symlinks as
//! symlinks (the item comes back byte for byte); imports refuse or skip them (a cloned repo's link could point anywhere on the host).

rt::string_enum! {
    /// What `lstat` says a path is; `other` is a socket, FIFO or device.
    pub enum PathKind { File = "file", Dir = "dir", Symlink = "symlink", Other = "other" }
}

/// What `lstat` says `path` is (a symlink is never followed), or `None` when nothing is there.
pub async fn path_kind(path: &str) -> rt::Result<Option<PathKind>> {
    todo!()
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
    todo!()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyTreeOptions {
    pub refuse_symlinks: bool,
}

/// Copies a skill directory (or one file) from `src` to `dest` for an import or a copy between agents. `src` itself may be a symlink (the
/// host symlinks skill directories) and is followed; a symlink INSIDE it is refused (`IMPORT_FAILED`, nothing left at `dest`) or skipped
/// (listed in `skipped`), per `refuse_symlinks`. `dest` must not exist; its parent is created.
pub async fn copy_tree(src: &str, dest: &str, options: CopyTreeOptions) -> rt::Result<CopyResult> {
    todo!()
}

/// Moves `src` (a file, directory or symlink, never followed) to `dest`, which must not exist: a rename on the same filesystem; across
/// filesystems a copy into a temp sibling of `dest` (symlinks preserved, files fsynced), a rename into place, then the source removed.
pub async fn move_entry(src: &str, dest: &str) -> rt::Result<()> {
    todo!()
}
