//! Port of apps/daemon/src/agent-profile/infra/backups.ts
//!
//! The write backups (spec §4.1). Before every write or delete the previous file (or the whole directory, for a directory delete) is copied
//! to `<appdir>/daemon/agent-profile/backups/<agent>/<stamp>-<basename>`; each agent keeps a ring of its newest 50 entries. There is no UI
//! for them: they are the owner's undo by hand, and the verify-failed rollback's source.
//!
//! Entries sort by name: the stamp is a fixed-width UTC time, so lexical order is age order. Backups are 0700 directories; a copied file
//! keeps its own mode (a 0600 `.claude.json` stays 0600).
use async_trait::async_trait;
use rt::date::Date;
use std::rc::Rc;

/// The ring size per agent (spec §4.1).
const PROFILE_BACKUPS_KEEP: usize = 50;

/// What the writers of `fs_write` need of a [`ProfileBackups`]. A trait because session profiles override `save` (TS `class NoBackups
/// extends ProfileBackups`).
#[async_trait(?Send)]
pub trait BackupStore {
    /// See [`ProfileBackups::save`].
    async fn save(&self, agent: &str, path: &str) -> rt::Result<Option<String>>;
    /// See [`ProfileBackups::restore`].
    async fn restore(&self, backup_path: &str, target: &str) -> rt::Result<()>;
}

#[derive(Clone, Default)]
pub struct ProfileBackupsOptions {
    /// `agent_profile_backups_dir(appdir)`.
    pub dir: String,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
}

/// Shared as `Rc<ProfileBackups>`, which coerces to the `Rc<dyn BackupStore>` of the write options.
pub struct ProfileBackups {
    pub dir: String,
    now: Rc<dyn Fn() -> Date>,
}
impl ProfileBackups {
    /// `new ProfileBackups(options)`.
    pub fn new(options: ProfileBackupsOptions) -> Self {
        Self { dir: options.dir, now: options.now.unwrap_or_else(|| Rc::new(Date::now)) }
    }

    /// Copies what is at `path` now (a file, a directory tree, or a symlink as a symlink, never followed) into the agent's ring, then prunes
    /// the ring. Answers the backup's path, or `None` when nothing is at `path` (a new file has no previous version).
    pub async fn save(&self, agent: &str, path: &str) -> rt::Result<Option<String>> {
        todo!()
    }

    /// Puts a file backup back at `target` after a failed write: it is copied beside `target` and renamed over it. The backup stays in the ring.
    pub async fn restore(&self, backup_path: &str, target: &str) -> rt::Result<()> {
        todo!()
    }
}
#[async_trait(?Send)]
impl BackupStore for ProfileBackups {
    async fn save(&self, agent: &str, path: &str) -> rt::Result<Option<String>> {
        ProfileBackups::save(self, agent, path).await
    }
    async fn restore(&self, backup_path: &str, target: &str) -> rt::Result<()> {
        ProfileBackups::restore(self, backup_path, target).await
    }
}
