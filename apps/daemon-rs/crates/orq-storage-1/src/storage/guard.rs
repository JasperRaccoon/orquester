//! Port of apps/daemon/src/storage/guard.ts
//!
//! The storage action guard: which scanned paths the Storage view may delete, rename or download. Separate from the /api/fs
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
use super::gdu::KERNEL_TREES;
use super::types::StorageGuardPort;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{StorageErrorCode, StorageNodeActions, StorageNodeProject};
use orq_config_3::config_pkg::{app_config_dir, daemon_config_dir};
use rt::Result;
use rt::fs::{self, Stats};
use rt::path::{basename, dirname, join, resolve};
use std::cell::RefCell;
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
    /// Read per evaluation, like `fs_root`: a running daemon can move both.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// The path and everything inside it.
    Subtree,
    /// Only the path.
    Exact,
}

struct Rule {
    path: String,
    scope: Scope,
    label: String,
}

fn add(rules: &mut Vec<Rule>, path: &str, scope: Scope, label: &str) {
    rules.extend(path_forms(path).into_iter().map(|path| Rule { path, scope, label: label.to_owned() }));
}

/// Mount point → read-only.
type MountMap = Rc<IndexMap<String, bool>>;

struct HostGuard {
    root_dir: String,
    workspaces_dir: String,
    homes: Vec<String>,
    /// Inside the home, only these trees are downloadable (the workspaces, and the file browser's root when the home holds it: the Files
    /// tab serves it anyway).
    home_exceptions: Vec<String>,
    kernel_rules: Vec<Rule>,
    protected_rules: Vec<Rule>,
    secret_rules: Vec<Rule>,
    mount_points: Rc<dyn Fn() -> Vec<MountPoint>>,
    /// When they were read, and the mounts.
    mounts: RefCell<Option<(i64, MountMap)>>,
}
impl HostGuard {
    fn mount_map(&self, fresh: bool) -> MountMap {
        let now = rt::time::now_ms();
        let cached = self.mounts.borrow().clone();
        if let Some((_, map)) = cached.filter(|(at, _)| !fresh && now - at <= MOUNTS_TTL_MS) {
            return map;
        }
        let map: MountMap = Rc::new((self.mount_points)().into_iter().map(|mount| (resolve(&[&mount.path]), mount.read_only)).collect());
        self.mounts.replace(Some((now, map.clone())));
        map
    }

    /// "the kernel's /proc" when `path` is in a kernel pseudo-filesystem.
    fn kernel_tree(&self, path: &str) -> Option<&str> {
        self.kernel_rules.iter().find(|rule| path == rule.path || is_inside(path, &rule.path)).map(|rule| rule.label.as_str())
    }

    fn modify_reason(&self, path: &str, fresh_mounts: bool) -> Option<String> {
        if path == self.root_dir {
            return Some("The filesystem root can't be changed.".to_owned());
        }
        if let Some(kernel) = self.kernel_tree(path) {
            return Some(format!("This is {kernel}, not stored data."));
        }
        for rule in &self.protected_rules {
            if path == rule.path || (rule.scope == Scope::Subtree && is_inside(path, &rule.path)) {
                return Some(format!("This is {}.", rule.label));
            }
        }
        let mounts = self.mount_map(fresh_mounts);
        if mounts.contains_key(path) {
            return Some("This is a mount point (the root of a filesystem).".to_owned());
        }
        if dirname(path) == self.root_dir {
            return Some("Top-level system folders can't be changed.".to_owned());
        }
        for rule in &self.protected_rules {
            if is_inside(&rule.path, path) {
                return Some(format!("It contains {} ({}).", rule.path, rule.label));
            }
        }
        let mut nearest: Option<(&str, bool)> = None;
        for (mount, read_only) in mounts.iter() {
            if is_inside(mount, path) {
                return Some(format!("It contains the mount point {mount}."));
            }
            if is_inside(path, mount) && nearest.is_none_or(|(nearest, _)| mount.len() > nearest.len()) {
                nearest = Some((mount, *read_only));
            }
        }
        if let Some((_, true)) = nearest {
            return Some("Read-only for Orquester (this filesystem is mounted read-only in the daemon's sandbox).".to_owned());
        }
        None
    }

    fn in_home_exceptions(&self, path: &str) -> bool {
        self.home_exceptions.iter().any(|dir| path == dir || is_inside(path, dir))
    }

    /// Download refused for `path` itself (not for what a folder contains).
    fn own_download_reason(&self, path: &str) -> Option<String> {
        // Secrets first: they win over a workspaces root or fsRoot configured to overlap them.
        for rule in &self.secret_rules {
            if path == rule.path || is_inside(path, &rule.path) {
                return Some(format!("Not downloadable: this is {}.", rule.label));
            }
        }
        if let Some(kernel) = self.kernel_tree(path) {
            return Some(format!("Not downloadable: this is {kernel}, not stored data."));
        }
        if self.homes.iter().any(|home| path == home || is_inside(path, home)) && !self.in_home_exceptions(path) {
            return Some(
                "Not downloadable: files in Orquester's home can hold credentials; download from the Files tab or a workspace instead.".to_owned(),
            );
        }
        None
    }

    fn download_reason(&self, path: &str) -> Option<String> {
        if let Some(own) = self.own_download_reason(path) {
            return Some(own);
        }
        for rule in self.secret_rules.iter().chain(&self.kernel_rules) {
            if is_inside(&rule.path, path) {
                return Some(format!("Not downloadable: it contains {} ({}), which its zip would include.", rule.path, rule.label));
            }
        }
        for home in &self.homes {
            if is_inside(home, path) {
                return Some(format!(
                    "Not downloadable: it contains {home} (Orquester's home, which can hold credentials), which its zip would include."
                ));
            }
        }
        None
    }

    fn actions(&self, path: &str, fresh_mounts: bool) -> StorageNodeActions {
        let modify = self.modify_reason(path, fresh_mounts);
        StorageNodeActions {
            delete: modify.clone(),
            rename: modify,
            download: self.download_reason(path),
            confirm_delete: !is_inside(path, &self.workspaces_dir),
        }
    }
}
impl StorageGuardPort for HostGuard {
    fn actions_for(&self, path: &str) -> StorageNodeActions {
        self.actions(path, false)
    }

    fn project_for(&self, path: &str) -> Option<StorageNodeProject> {
        if !is_inside(path, &self.workspaces_dir) {
            return None;
        }
        let mut segments = path[self.workspaces_dir.len()..].split('/').filter(|segment| !segment.is_empty());
        let (workspace, project) = (segments.next()?, segments.next()?);
        if workspace.starts_with('.') || project.starts_with('.') {
            return None;
        }
        let project_path = join(&[&self.workspaces_dir, workspace, project]);
        Some(StorageNodeProject { workspace: workspace.to_owned(), project: project.to_owned(), project_path })
    }
}
#[async_trait(?Send)]
impl StorageGuard for HostGuard {
    async fn check(&self, action: StorageAction, raw_path: &str) -> Result<StorageGuardCheck> {
        let Some((path, stats)) = resolve_target(action, raw_path).await? else {
            return Ok(StorageGuardCheck::Refused {
                status: 404,
                code: StorageErrorCode::StoragePathNotFound,
                message: "No such file or folder.".to_owned(),
            });
        };
        let actions = self.actions(&path, true);
        let reason = match action {
            StorageAction::Delete => &actions.delete,
            StorageAction::Rename => &actions.rename,
            StorageAction::Download => &actions.download,
        };
        Ok(match reason {
            Some(reason) => StorageGuardCheck::Refused { status: 403, code: StorageErrorCode::StorageForbidden, message: reason.clone() },
            None => StorageGuardCheck::Allowed { path, stats, actions },
        })
    }
}

/// The guard over the roots as they are at each evaluation.
struct LiveGuard {
    config: StorageGuardConfig,
    /// The roots it was built for, and the guard.
    built: RefCell<Option<(String, String, Rc<HostGuard>)>>,
}
impl LiveGuard {
    fn current(&self) -> Rc<HostGuard> {
        let (workspaces_dir, fs_root) = ((self.config.workspaces_dir)(), (self.config.fs_root)());
        let mut built = self.built.borrow_mut();
        match &*built {
            Some((dir, root, guard)) if *dir == workspaces_dir && *root == fs_root => guard.clone(),
            _ => {
                let guard = Rc::new(guard_of(&self.config, &workspaces_dir, &fs_root));
                *built = Some((workspaces_dir, fs_root, guard.clone()));
                guard
            }
        }
    }
}
impl StorageGuardPort for LiveGuard {
    fn actions_for(&self, path: &str) -> StorageNodeActions {
        self.current().actions_for(path)
    }

    fn project_for(&self, path: &str) -> Option<StorageNodeProject> {
        self.current().project_for(path)
    }
}
#[async_trait(?Send)]
impl StorageGuard for LiveGuard {
    async fn check(&self, action: StorageAction, raw_path: &str) -> Result<StorageGuardCheck> {
        self.current().check(action, raw_path).await
    }
}

/// The guard of a host. Its paths are canonicalised once per pair of roots.
pub fn create_storage_guard(config: StorageGuardConfig) -> Rc<dyn StorageGuard> {
    Rc::new(LiveGuard { config, built: RefCell::new(None) })
}

fn guard_of(config: &StorageGuardConfig, workspaces_root: &str, browser_root: &str) -> HostGuard {
    let root_dir = canonical(&config.root_dir);
    let workspaces_dir = canonical(workspaces_root);
    let fs_root = canonical(browser_root);
    let homes = unique([canonical(&config.appdir), canonical(&config.home_dir)]);
    let home_exceptions = unique([workspaces_dir.clone(), fs_root])
        .into_iter()
        .filter(|dir| homes.iter().any(|home| dir == home || is_inside(dir, home)))
        .collect();

    let (mut kernel_rules, mut protected_rules, mut secret_rules) = (Vec::new(), Vec::new(), Vec::new());
    for tree in KERNEL_TREES {
        add(&mut kernel_rules, &join(&[&root_dir, tree]), Scope::Subtree, &format!("the kernel's {tree}"));
    }

    let (daemon_state, client_config) = (daemon_config_dir(&config.appdir), app_config_dir(&config.appdir));
    add(&mut protected_rules, &daemon_state, Scope::Subtree, "Orquester's daemon state");
    add(&mut protected_rules, &client_config, Scope::Subtree, "Orquester's client config");
    add(&mut protected_rules, &config.daemon_checkout_dir, Scope::Subtree, "the running Orquester daemon's checkout");
    add(&mut protected_rules, workspaces_root, Scope::Exact, "the workspaces root");
    add(&mut protected_rules, browser_root, Scope::Exact, "the file browser's root");
    for dir in &config.tool_dirs {
        add(&mut protected_rules, dir, Scope::Subtree, "Orquester's host tools");
    }
    for home in &homes {
        for name in HOME_PROTECTED {
            let label = format!("{name}, which the Orquester service needs for chats, tools or git");
            add(&mut protected_rules, &join(&[home, name]), Scope::Subtree, &label);
        }
    }

    add(&mut secret_rules, &daemon_state, Scope::Subtree, "Orquester's daemon state (keys, sessions, agent accounts)");
    add(&mut secret_rules, &client_config, Scope::Subtree, "Orquester's client config (remote connection passwords)");
    for path in config.secret_paths.iter().flatten() {
        add(&mut secret_rules, path, Scope::Subtree, "credentials");
        add(&mut protected_rules, path, Scope::Subtree, "Orquester's host configuration");
    }

    HostGuard {
        root_dir,
        workspaces_dir,
        homes,
        home_exceptions,
        kernel_rules,
        protected_rules,
        secret_rules,
        mount_points: config.mount_points.clone(),
        mounts: RefCell::new(None),
    }
}

/// Mount points of this process' mount namespace, bind mounts included (field 5 of `file`, default `/proc/self/mountinfo`, octal escapes
/// decoded), each with whether its per-mount options (field 6) say `ro`. A path mounted more than once is reported once, as its last
/// (topmost) mount. Empty when the file is unreadable.
pub fn read_mount_points(file: Option<&str>) -> Vec<MountPoint> {
    let Ok(text) = fs::sync::read_file_to_string(file.unwrap_or("/proc/self/mountinfo")) else { return Vec::new() };
    let mut points: IndexMap<String, bool> = IndexMap::new();
    for line in text.split('\n') {
        let fields: Vec<&str> = line.split(' ').collect();
        let Some(field) = fields.get(4).filter(|field| !field.is_empty()) else { continue };
        let path = rt::re!(r"\\([0-7]{3})", "g").replace_with(field, |m| {
            rt::str16::from_char_code(&[u16::from_str_radix(m.str(1), 8).unwrap_or_default()])
        });
        points.insert(path, fields.get(5).is_some_and(|options| options.split(',').any(|option| option == "ro")));
    }
    points.into_iter().map(|(path, read_only)| MountPoint { path, read_only }).collect()
}

/// Where the request's path really is. delete/rename act on the entry itself, so a final symlink is not followed: realpath(parent) +
/// basename. download reads through it, so the whole path is realpath'd and the target judged.
async fn resolve_target(action: StorageAction, raw_path: &str) -> Result<Option<(String, Stats)>> {
    let absolute = resolve(&[raw_path]);
    let found: Result<(String, Stats)> = async {
        if action == StorageAction::Download {
            let path = fs::realpath(&absolute).await?;
            let stats = fs::stat(&path).await?;
            return Ok((path, stats));
        }
        let parent = dirname(&absolute);
        let path = if parent == absolute {
            fs::realpath(&absolute).await?
        } else {
            join(&[&fs::realpath(&parent).await?, &basename(&absolute)])
        };
        let stats = fs::lstat(&path).await?;
        Ok((path, stats))
    }
    .await;
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if matches!(error.code(), Some("ENOENT" | "ENOTDIR" | "ELOOP")) => Ok(None),
        Err(error) => Err(error),
    }
}

/// realpath, or (for a missing path) its deepest existing ancestor's realpath + the rest.
fn canonical(path: &str) -> String {
    let absolute = resolve(&[path]);
    if let Ok(real) = fs::sync::realpath(&absolute) {
        return real;
    }
    let parent = dirname(&absolute);
    if parent == absolute { absolute } else { join(&[&canonical(&parent), &basename(&absolute)]) }
}

/// A configured path as the entry itself (a final symlink kept) and as what it resolves to.
fn path_forms(path: &str) -> Vec<String> {
    let absolute = resolve(&[path]);
    let parent = dirname(&absolute);
    let literal = if parent == absolute { absolute.clone() } else { join(&[&canonical(&parent), &basename(&absolute)]) };
    unique([literal, canonical(&absolute)])
}

/// Segment-aware: `child` is strictly inside `parent` (`/a/bc` is not inside `/a/b`).
fn is_inside(child: &str, parent: &str) -> bool {
    child != parent && child.strip_prefix(parent).is_some_and(|rest| parent.ends_with('/') || rest.starts_with('/'))
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    values.into_iter().collect::<IndexSet<_>>().into_iter().collect()
}

#[cfg(test)]
#[path = "guard_test.rs"]
mod guard_test;
