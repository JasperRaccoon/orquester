//! What `lock`, `unlock` and `check` take, and the defaults.
use crate::fs::{LockFs, node_fs};
use crate::retry::Retries;
use rt::Error;
use std::rc::Rc;

/// `(error) => void`.
pub type OnCompromised = Rc<dyn Fn(&Error)>;

/// `LockOptions`. `None` is a key left out. Milliseconds.
#[derive(Clone, Default)]
pub struct LockOptions {
    /// Age from which a lock counts as abandoned: 10000 by default, never below 2000.
    pub stale: Option<i64>,
    /// How often the holder refreshes it: half of `stale` by default and at most, never below 1000.
    pub update: Option<i64>,
    /// None by default: a held lock fails at once.
    pub retries: Option<Retries>,
    /// Whether the file is resolved through links, and so has to exist: true by default.
    pub realpath: Option<bool>,
    /// `node:fs` by default.
    pub fs: Option<Rc<dyn LockFs>>,
    /// The lock was lost (`ECOMPROMISED`): somebody took it, or it could not be kept fresh. By default the original
    /// throws from its timer; here that goes to `rt::tick::uncaught`.
    pub on_compromised: Option<OnCompromised>,
    /// `<file>.lock` by default.
    pub lockfile_path: Option<String>,
}
impl LockOptions {
    /// `{ ...this, ...over }`.
    pub fn merge(self, over: LockOptions) -> Self {
        Self {
            stale: over.stale.or(self.stale),
            update: over.update.or(self.update),
            retries: over.retries.or(self.retries),
            realpath: over.realpath.or(self.realpath),
            fs: over.fs.or(self.fs),
            on_compromised: over.on_compromised.or(self.on_compromised),
            lockfile_path: over.lockfile_path.or(self.lockfile_path),
        }
    }
}

/// `UnlockOptions`: `realpath` and `lockfile_path` as they were given to `lock`.
#[derive(Clone, Default)]
pub struct UnlockOptions {
    pub realpath: Option<bool>,
    pub fs: Option<Rc<dyn LockFs>>,
    pub lockfile_path: Option<String>,
}

/// `CheckOptions`: those the lock would be taken with.
#[derive(Clone, Default)]
pub struct CheckOptions {
    /// 10000 by default, never below 2000.
    pub stale: Option<i64>,
    pub realpath: Option<bool>,
    pub fs: Option<Rc<dyn LockFs>>,
    pub lockfile_path: Option<String>,
}

/// What all three share, with the defaults in.
#[derive(Clone)]
pub(crate) struct Place {
    pub fs: Rc<dyn LockFs>,
    pub realpath: bool,
    pub lockfile_path: Option<String>,
}
impl Place {
    fn new(fs: Option<Rc<dyn LockFs>>, realpath: Option<bool>, lockfile_path: Option<String>) -> Self {
        Self { fs: fs.unwrap_or_else(node_fs), realpath: realpath.unwrap_or(true), lockfile_path: lockfile_path.filter(|p| !p.is_empty()) }
    }
    /// `getLockFile(file, options)`.
    pub fn lockfile(&self, file: &str) -> String {
        self.lockfile_path.clone().unwrap_or_else(|| format!("{file}.lock"))
    }
}
impl From<UnlockOptions> for Place {
    fn from(o: UnlockOptions) -> Self {
        Self::new(o.fs, o.realpath, o.lockfile_path)
    }
}

pub(crate) struct Options {
    pub place: Place,
    pub stale: i64,
    pub update: i64,
    pub retries: Retries,
    pub on_compromised: OnCompromised,
}
impl From<LockOptions> for Options {
    fn from(o: LockOptions) -> Self {
        let stale = stale(o.stale);
        Self {
            place: Place::new(o.fs, o.realpath, o.lockfile_path),
            stale,
            update: o.update.unwrap_or(stale / 2).min(stale / 2).max(1000),
            retries: o.retries.unwrap_or(Retries::Count(0)),
            on_compromised: o.on_compromised.unwrap_or_else(|| Rc::new(rt::tick::uncaught)),
        }
    }
}
impl CheckOptions {
    pub(crate) fn resolve(self) -> (Place, i64) {
        (Place::new(self.fs, self.realpath, self.lockfile_path), stale(self.stale))
    }
}
fn stale(given: Option<i64>) -> i64 {
    given.unwrap_or(10_000).max(2000)
}
