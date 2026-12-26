//! Port of apps/daemon/src/storage/guard.ts
//!
//! The storage action guard (design §4): which scanned paths the Storage view may delete, rename or download. Separate from the /api/fs
//! `fsRoot` sandbox (storage actions reach the whole host), so it refuses, with a reason the UI shows:
//!
//! - every action: the kernel pseudo-filesystems (/proc, /sys, /dev, /run) and everything in them: not stored data, and
//!   /proc/self/environ is the daemon's env;
//! - delete/rename: the root, every direct child of it, every mount point, the daemon's and client's state (`<appdir>/daemon`,
//!   `<appdir>/app`), the running checkout, the workspaces root and fsRoot themselves, the host tool dirs, the service user's
//!   tool/credential dirs in its home (and the appdir), every ancestor of any of those, and anything on a filesystem mounted read-only in
//!   the daemon's namespace;
//! - download: the secrets (daemon state incl. agent-account homes, /etc/orquester…), everything in the service user's home and the appdir
//!   except the workspaces root (and fsRoot when it is in there), since a denylist of credential files can't be complete, and every folder
//!   that contains a refused path, since its zip would carry it along.
use super::types::StorageGuardPort;
use async_trait::async_trait;
use orq_api_5::api_pkg::{StorageErrorCode, StorageNodeActions};
use rt::Result;
use rt::fs::Stats;
use std::rc::Rc;

/// [`create_storage_guard`]'s host.
#[derive(Clone)]
pub struct StorageGuardConfig {
    /// "/" in production; a temp dir in tests.
    pub root_dir: String,
    /// Every mount point (bind mounts included), e.g. [`read_mount_points`]. Called per evaluation; keep it cheap.
    pub mount_points: Rc<dyn Fn() -> Vec<MountPoint>>,
    pub appdir: String,
    /// The service user's home (on a deployed host the same dir as the appdir).
    pub home_dir: String,
    pub workspaces_dir: String,
    pub fs_root: String,
    /// Repo root of the running daemon.
    pub daemon_checkout_dir: String,
    /// Host tool install dirs (e.g. /opt/orquester-tools, the resolved gdu binary's dir).
    pub tool_dirs: Vec<String>,
    /// Extra secret dirs/files refused for download (and protected), e.g. /etc/orquester. `None` is none.
    pub secret_paths: Option<Vec<String>>,
}

/// A mount of this process' namespace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountPoint {
    pub path: String,
    /// Mounted read-only in this process' mount namespace (e.g. systemd's ProtectSystem=strict).
    pub read_only: bool,
}

rt::string_enum! {
    /// What the Storage view can do to an entry.
    pub enum StorageAction {
        Delete = "delete",
        Rename = "rename",
        Download = "download",
    }
}

/// [`StorageGuard::check`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub enum StorageGuardCheck {
    /// TS `{ ok: true, … }`.
    Allowed {
        /// Canonical path to act on (delete/rename: the entry itself, a final symlink not followed; download: the real target).
        path: String,
        /// lstat (delete/rename) or stat (download) of `path`.
        stats: Stats,
        actions: StorageNodeActions,
    },
    /// TS `{ ok: false, … }`.
    Refused {
        /// 403 or 404.
        status: u16,
        /// `StorageForbidden` or `StoragePathNotFound`.
        code: StorageErrorCode,
        message: String,
    },
}
impl StorageGuardCheck {
    /// TS `check.ok`.
    pub fn ok(&self) -> bool {
        matches!(self, Self::Allowed { .. })
    }
}

/// The guard. `Rc<dyn StorageGuard>` coerces to `Rc<dyn StorageGuardPort>`.
#[async_trait(?Send)]
pub trait StorageGuard: StorageGuardPort {
    /// Resolve `raw_path` on the real filesystem and judge it for `action`. Missing → 404; refused → 403 with the reason. Fails on other
    /// OS errors (EACCES…).
    async fn check(&self, action: StorageAction, raw_path: &str) -> Result<StorageGuardCheck>;
}

/// The service's own entries in its home (and appdir) that delete/rename refuse.
const HOME_PROTECTED: [&str; 11] =
    ["bin", "tmp", ".local", ".npm-global", ".claude", ".claude.json", ".codex", ".grok", ".config", ".ssh", ".docker"];

/// Mount-point list freshness for `actions_for` (the tree annotates hundreds of nodes per response).
const MOUNTS_TTL_MS: i64 = 5_000;

/// The guard of a host; its paths are canonicalised once, here.
pub fn create_storage_guard(config: StorageGuardConfig) -> Rc<dyn StorageGuard> {
    todo!()
}

/// Mount points of this process' mount namespace, bind mounts included (field 5 of `file`, default `/proc/self/mountinfo`, octal escapes
/// decoded), each with whether its per-mount options (field 6) say `ro`. A path mounted more than once is reported once, as its last
/// (topmost) mount. Empty when the file is unreadable.
pub fn read_mount_points(file: Option<&str>) -> Vec<MountPoint> {
    todo!()
}
