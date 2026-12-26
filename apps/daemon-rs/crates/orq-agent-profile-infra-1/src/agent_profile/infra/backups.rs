//! Port of apps/daemon/src/agent-profile/infra/backups.ts
//!
//! The write backups (spec §4.1). Before every write or delete the previous file (or the whole directory, for a directory delete) is copied
//! to `<appdir>/daemon/agent-profile/backups/<agent>/<stamp>-<basename>`; each agent keeps a ring of its newest 50 entries. There is no UI
//! for them: they are the owner's undo by hand, and the verify-failed rollback's source.
//!
//! Entries sort by name: the stamp is a fixed-width UTC time, so lexical order is age order. Backups are 0700 directories; a copied file
//! keeps its own mode (a 0600 `.claude.json` stays 0600).
use super::names::assert_safe_segment;
use super::tree::{CopyEntryOptions, SymlinkPolicy, copy_entry, path_kind};
use async_trait::async_trait;
use rt::crypto::random_uuid;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path;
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

/// `20260928T101112345Z`: fixed width, so name order is time order.
fn stamp(date: &Date) -> rt::Result<String> {
    Ok(date.to_iso_string()?.replace(['-', ':', '.'], ""))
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
        assert_safe_segment(agent)?;
        if path_kind(path).await?.is_none() {
            return Ok(None);
        }
        let agent_dir = path::join(&[&self.dir, agent]);
        fs::mkdir(&agent_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        let base = path::basename(path);
        let at = stamp(&(self.now)())?;
        // Two saves inside one millisecond: `~2`, `~3`, … keep both, sorting after the first.
        let mut target = path::join(&[&agent_dir, &format!("{at}-{base}")]);
        let mut n = 2;
        while path_kind(&target).await?.is_some() {
            target = path::join(&[&agent_dir, &format!("{at}~{n}-{base}")]);
            n += 1;
        }
        copy_entry(path, &target, CopyEntryOptions::new(SymlinkPolicy::Preserve)).await?;
        self.prune(&agent_dir).await?;
        Ok(Some(target))
    }

    /// Puts a file backup back at `target` after a failed write: it is copied beside `target` and renamed over it. The backup stays in the ring.
    pub async fn restore(&self, backup_path: &str, target: &str) -> rt::Result<()> {
        if path_kind(backup_path).await?.is_none() {
            return Err(rt::Error::new(format!("Backup {backup_path} no longer exists.")));
        }
        let dir = path::dirname(target);
        fs::mkdir(&dir, MkdirOptions::RECURSIVE).await?;
        let tmp = path::join(&[&dir, &format!(".{}.{}.restore", path::basename(target), random_uuid())]);
        let restored = async {
            copy_entry(backup_path, &tmp, CopyEntryOptions { fsync: true, ..CopyEntryOptions::new(SymlinkPolicy::Preserve) }).await?;
            fs::rename(&tmp, target).await
        };
        if let Err(error) = restored.await {
            let _ = fs::rm(&tmp, RmOptions::RECURSIVE_FORCE).await;
            return Err(error);
        }
        Ok(())
    }

    async fn entries(&self, agent_dir: &str) -> Vec<String> {
        let Ok(mut names) = fs::readdir(agent_dir).await else { return Vec::new() };
        names.retain(|name| !name.starts_with('.'));
        rt::sort::sort(&mut names);
        names
    }

    async fn prune(&self, agent_dir: &str) -> rt::Result<()> {
        let names = self.entries(agent_dir).await;
        for name in &names[..names.len().saturating_sub(PROFILE_BACKUPS_KEEP)] {
            fs::rm(&path::join(&[agent_dir, name]), RmOptions::RECURSIVE_FORCE).await?;
        }
        Ok(())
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

#[cfg(test)]
#[path = "backups_test.rs"]
mod backups_test;
