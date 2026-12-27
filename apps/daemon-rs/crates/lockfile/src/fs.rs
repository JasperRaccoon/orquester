//! The five calls a lock is made of, and `mtime-precision.js`.
use rt::fs::{FileTime, MkdirOptions, Stats, sync};
use rt::{Result, blocking, time::now_ms};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// `(error, result) => void`.
pub type Callback<T> = Box<dyn FnOnce(Result<T>)>;

/// The `fs` option. Every method does the real thing unless overridden, as `{ ...fs, mkdir }` would; an override may
/// call `done` at once or later, and hand on to [`NodeFs`].
pub trait LockFs {
    fn mkdir(&self, path: &str, done: Callback<()>) {
        off_thread(path, |p| sync::mkdir(p, MkdirOptions::default()).map(drop), done);
    }
    fn realpath(&self, path: &str, done: Callback<String>) {
        off_thread(path, sync::realpath, done);
    }
    fn stat(&self, path: &str, done: Callback<Stats>) {
        off_thread(path, sync::stat, done);
    }
    fn rmdir(&self, path: &str, done: Callback<()>) {
        off_thread(path, sync::rmdir, done);
    }
    /// `atime` and `mtime` are the same Date, in milliseconds.
    fn utimes(&self, path: &str, time_ms: i64, done: Callback<()>) {
        off_thread(path, move |p| touch(p, time_ms), done);
    }
    /// `mkdirSync`, and so on: what `lock_sync` and the clean-up at exit use.
    fn mkdir_sync(&self, path: &str) -> Result<()> {
        sync::mkdir(path, MkdirOptions::default()).map(drop)
    }
    fn realpath_sync(&self, path: &str) -> Result<String> {
        sync::realpath(path)
    }
    fn stat_sync(&self, path: &str) -> Result<Stats> {
        sync::stat(path)
    }
    fn rmdir_sync(&self, path: &str) -> Result<()> {
        sync::rmdir(path)
    }
    fn utimes_sync(&self, path: &str, time_ms: i64) -> Result<()> {
        touch(path, time_ms)
    }
}
fn touch(path: &str, time_ms: i64) -> Result<()> {
    sync::utimes(path, FileTime::date(time_ms), FileTime::date(time_ms))
}
fn off_thread<T: Send + 'static>(path: &str, call: impl FnOnce(&str) -> Result<T> + Send + 'static, done: Callback<T>) {
    let path = path.to_owned();
    rt::spawn(async move { done(blocking(move || call(&path)).await) }).detach();
}

/// `node:fs`.
pub struct NodeFs;
impl LockFs for NodeFs {}
thread_local!(static NODE_FS: Rc<dyn LockFs> = Rc::new(NodeFs));
pub(crate) fn node_fs() -> Rc<dyn LockFs> {
    NODE_FS.with(Clone::clone)
}

/// `createSyncFs(fs)`: everything done by the time the call returns.
pub(crate) struct SyncFs(pub Rc<dyn LockFs>);
impl LockFs for SyncFs {
    fn mkdir(&self, path: &str, done: Callback<()>) {
        done(self.0.mkdir_sync(path));
    }
    fn realpath(&self, path: &str, done: Callback<String>) {
        done(self.0.realpath_sync(path));
    }
    fn stat(&self, path: &str, done: Callback<Stats>) {
        done(self.0.stat_sync(path));
    }
    fn rmdir(&self, path: &str, done: Callback<()>) {
        done(self.0.rmdir_sync(path));
    }
    fn utimes(&self, path: &str, time_ms: i64, done: Callback<()>) {
        done(self.0.utimes_sync(path, time_ms));
    }
    fn rmdir_sync(&self, path: &str) -> Result<()> {
        self.0.rmdir_sync(path)
    }
}

/// How finely a file system keeps an mtime.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Precision {
    Seconds,
    Milliseconds,
}
impl Precision {
    /// `getMtime(precision)`: now, as the file system will give it back.
    pub fn mtime(self) -> i64 {
        match self {
            Self::Seconds => ceil_to_second(now_ms()),
            Self::Milliseconds => now_ms(),
        }
    }
}
fn ceil_to_second(ms: i64) -> i64 {
    -(-ms).div_euclid(1000) * 1000
}

// The original keeps it on the `fs` object, under a symbol.
thread_local!(static KNOWN: RefCell<Vec<(Weak<dyn LockFs>, Precision)>> = const { RefCell::new(Vec::new()) });
fn known(fs: &Rc<dyn LockFs>) -> Option<Precision> {
    KNOWN.with_borrow_mut(|all| {
        all.retain(|(of, _)| of.strong_count() > 0);
        all.iter().find(|(of, _)| std::ptr::addr_eq(of.as_ptr(), Rc::as_ptr(fs))).map(|(_, precision)| *precision)
    })
}

/// `probe(file, fs, callback)`: the file's mtime, once it is set to one that shows the precision.
pub(crate) fn probe(path: &str, fs: &Rc<dyn LockFs>, done: Callback<(i64, Precision)>) {
    if let Some(precision) = known(fs) {
        return fs.stat(path, Box::new(move |stat| done(stat.map(|s| (s.mtime.date(), precision)))));
    }
    // "Not on the second".
    let mtime = ceil_to_second(now_ms()) + 5;
    let (path2, fs2) = (path.to_owned(), fs.clone());
    let stat = move |set: Result<()>| {
        if let Err(e) = set {
            return done(Err(e));
        }
        let of = Rc::downgrade(&fs2);
        fs2.stat(
            &path2,
            Box::new(move |stat| {
                done(stat.map(|s| {
                    let mtime = s.mtime.date();
                    let precision = if mtime % 1000 == 0 { Precision::Seconds } else { Precision::Milliseconds };
                    KNOWN.with_borrow_mut(|all| all.push((of, precision)));
                    (mtime, precision)
                }))
            }),
        );
    };
    fs.utimes(path, mtime, Box::new(stat));
}
