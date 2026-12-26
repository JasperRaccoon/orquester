//! Port of apps/daemon/src/agent-profile/infra/fs-write.ts
//!
//! The ONLY way an adapter writes or deletes an agent's files (spec §4.5). Every write:
//!
//!  1. goes to the REAL file: `target` is resolved through every symlink (a dangling one included, to the file it names), so a link into a
//!     dotfiles repo or a managed account home's shared link is written through and never replaced by a regular file: the `write_file_atomic`
//!     rule of `agent_hooks`, extended to paths that do not exist yet;
//!  2. keeps the existing file's mode (a 0600 `.claude.json` stays 0600), else uses `default_mode`;
//!  3. is preceded by a backup of the previous version (`ProfileBackups`);
//!  4. is atomic: a unique temp file in the same directory, fsynced, renamed over.
//!
//! `write_profile_file_verified` adds the re-parse check: a file that no longer parses is put back from its backup and the mutation fails with
//! 500 `WRITE_VERIFY_FAILED`.
use super::backups::BackupStore;
use std::rc::Rc;

/// Symlink hops followed before giving up, as the kernel does (`ELOOP`).
const MAX_SYMLINK_HOPS: usize = 40;

#[derive(Clone)]
pub struct ProfileWriteOptions {
    /// An `Rc<ProfileBackups>`.
    pub backups: Rc<dyn BackupStore>,
    /// The backup ring the previous version goes to (`claude`, `codex`, …).
    pub agent: String,
    /// Mode of a file that does not exist yet; an existing file keeps its own. Default 0644.
    pub default_mode: Option<i64>,
}
impl ProfileWriteOptions {
    /// `{ backups, agent }`.
    pub fn new(backups: Rc<dyn BackupStore>, agent: impl Into<String>) -> Self {
        Self { backups, agent: agent.into(), default_mode: None }
    }
    /// `{ ...this, defaultMode }`.
    pub fn with_default_mode(mut self, mode: i64) -> Self {
        self.default_mode = Some(mode);
        self
    }
    /// `{ ...this, verify }`.
    pub fn verified(&self, verify: impl Fn(&str) -> rt::Result<()> + 'static) -> VerifiedWriteOptions {
        VerifiedWriteOptions { write: self.clone(), verify: Rc::new(verify) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileWriteResult {
    /// The real path written (symlinks resolved).
    pub path: String,
    /// Where the previous version was saved; `None` when the file is new.
    pub backup: Option<String>,
}

/// The real path a write of `target` lands on: `realpath(target)` when it exists; otherwise the realpath of its nearest existing ancestor plus
/// the rest, following any dangling symlink on the way to the file it names.
pub async fn resolve_write_target(target: &str) -> rt::Result<String> {
    todo!()
}

/// Writes `content` to the real file behind `target` (see the module header): parents created, previous version backed up, mode kept, temp +
/// fsync + rename. Refuses with `INVALID_REQUEST` when the target is a directory.
pub async fn write_profile_file(target: &str, content: impl AsRef<[u8]>, options: &ProfileWriteOptions) -> rt::Result<ProfileWriteResult> {
    todo!()
}

/// [`ProfileWriteOptions`] with the re-parse check; see [`ProfileWriteOptions::verified`].
#[derive(Clone)]
pub struct VerifiedWriteOptions {
    pub write: ProfileWriteOptions,
    /// The parser the adapter reads this file with; it fails when the text does not parse. Runs on the text re-read from disk after the write.
    pub verify: Rc<dyn Fn(&str) -> rt::Result<()>>,
}

/// [`write_profile_file`], then re-read the file and run `verify` on it. When it fails, the previous version is put back (or the new file
/// removed, when there was none) and the error is `WRITE_VERIFY_FAILED`.
pub async fn write_profile_file_verified(
    target: &str,
    content: impl AsRef<[u8]>,
    options: &VerifiedWriteOptions,
) -> rt::Result<ProfileWriteResult> {
    todo!()
}

/// What [`remove_profile_path`] did.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RemovedProfilePath {
    pub removed: bool,
    pub backup: Option<String>,
}

/// Backs up, then deletes, the file or directory at `target` (`default_mode` is not read). When `target` itself is a symlink only the link goes
/// (and only the link is backed up): a symlinked skill directory's real contents are never touched. Answers `removed: false` when nothing was there.
pub async fn remove_profile_path(target: &str, options: &ProfileWriteOptions) -> rt::Result<RemovedProfilePath> {
    todo!()
}

/// The file's text, or `None` when it does not exist. Any other read error is returned.
pub async fn read_text_if_exists(path: &str) -> rt::Result<Option<String>> {
    todo!()
}
