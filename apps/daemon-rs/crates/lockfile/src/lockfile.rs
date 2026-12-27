//! `lib/lockfile.js`, in callbacks as it is: what an `fs` answers at once goes on at once, which the sync API needs.
use crate::fs::{Callback, Precision, SyncFs, node_fs, probe};
use crate::options::{CheckOptions, LockOptions, Options, Place, UnlockOptions};
use crate::retry::{Operation, Retries};
use indexmap::IndexMap;
use rt::fs::Stats;
use rt::process::{self, Signal};
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Deferred, Error, Result, path};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

/// A lock this process holds.
pub(crate) struct Lock {
    lockfile_path: String,
    /// The mtime this process gave it last.
    mtime: Cell<i64>,
    precision: Precision,
    options: Rc<Options>,
    last_update: Cell<i64>,
    update_delay: Cell<Option<i64>>,
    pending: RefCell<Option<Pending>>,
    released: Cell<bool>,
}
/// `lock.updateTimeout`.
struct Pending {
    timer: Timer,
    due: i64,
    options: Rc<Options>,
}

thread_local! {
    /// By canonical path of the file.
    static LOCKS: RefCell<IndexMap<String, Rc<Lock>>> = RefCell::default();
    /// The time a `testing::tick` has got to.
    static TICKING: Cell<Option<i64>> = const { Cell::new(None) };
}
fn held(file: &str) -> Option<Rc<Lock>> {
    LOCKS.with_borrow(|l| l.get(file).cloned())
}
fn coded(message: &str, code: &str) -> Error {
    Error::new(message).with_code(code)
}
fn already_held(file: &str) -> Error {
    coded("Lock file is already being held", "ELOCKED").with_prop("file", file)
}
fn is_stale(stat: &Stats, stale: i64) -> bool {
    stat.mtime.date() < now_ms() - stale
}

fn resolve_canonical_path(file: &str, place: &Place, done: Callback<String>) {
    match place.realpath {
        true => place.fs.realpath(file, done),
        false => done(Ok(path::resolve(&[file]))),
    }
}

/// Making the directory is what takes the lock. `stale` 0 skips the look at its age, so that this ends.
fn acquire(file: String, options: Rc<Options>, stale: i64, done: Callback<(i64, Precision)>) {
    let lockfile = options.place.lockfile(&file);
    let fs = options.place.fs.clone();
    let path = lockfile.clone();
    let made = move |made: Result<()>| {
        let fs = options.place.fs.clone();
        let Err(e) = made else {
            let path = lockfile.clone();
            let probed = move |probed: Result<_>| {
                if probed.is_err() {
                    options.place.fs.rmdir(&path, Box::new(|_| {}));
                }
                done(probed);
            };
            return probe(&lockfile, &fs, Box::new(probed));
        };
        if e.code() != Some("EEXIST") {
            return done(Err(e));
        }
        if stale <= 0 {
            return done(Err(already_held(&file)));
        }
        let looked = move |stat: Result<Stats>| match stat {
            // It went meanwhile.
            Err(e) if e.code() == Some("ENOENT") => acquire(file, options, 0, done),
            Err(e) => done(Err(e)),
            Ok(stat) if !is_stale(&stat, stale) => done(Err(already_held(&file))),
            Ok(_) => {
                let place = options.place.clone();
                let removed = {
                    let file = file.clone();
                    move |removed: Result<()>| match removed {
                        Err(e) => done(Err(e)),
                        Ok(()) => acquire(file, options, 0, done),
                    }
                };
                remove_lock(&file, &place, Box::new(removed));
            }
        };
        fs.stat(&lockfile, Box::new(looked));
    };
    fs.mkdir(&path, Box::new(made));
}

fn remove_lock(file: &str, place: &Place, done: Callback<()>) {
    let gone = |r: Result<()>| if r.as_ref().is_err_and(|e| e.code() == Some("ENOENT")) { Ok(()) } else { r };
    place.fs.rmdir(&place.lockfile(file), Box::new(move |r| done(gone(r))));
}

/// Arms the next refresh.
fn update_lock(file: &str, options: &Rc<Options>) {
    // A lock may have been released, or taken twice and released once, while its refresh was under way.
    let Some(lock) = held(file) else {
        return rt::tick::uncaught(&Error::type_error("Cannot read properties of undefined (reading 'updateTimeout')"));
    };
    if lock.pending.borrow().is_some() {
        return;
    }
    let delay = lock.update_delay.get().unwrap_or(options.update);
    lock.update_delay.set(Some(delay));
    let (name, of) = (file.to_owned(), lock.clone());
    let timer = set_timeout(delay, move || refresh(&name, of)).unref();
    let due = TICKING.get().unwrap_or_else(now_ms) + delay;
    *lock.pending.borrow_mut() = Some(Pending { timer, due, options: options.clone() });
}

fn refresh(file: &str, lock: Rc<Lock>) {
    let Some(Pending { options, .. }) = lock.pending.take() else { return };
    let over_threshold = {
        let (lock, stale) = (lock.clone(), options.stale);
        move || lock.last_update.get() + stale < now_ms()
    };
    let (fs, lockfile, file) = (options.place.fs.clone(), lock.lockfile_path.clone(), file.to_owned());
    // Tried again, unless it is gone or too old by now.
    let failed = {
        let (file, lock, options) = (file.clone(), lock.clone(), options.clone());
        move |e: Error, over: bool| {
            if e.code() == Some("ENOENT") || over {
                return set_lock_as_compromised(&file, &lock, e.with_code("ECOMPROMISED"));
            }
            lock.update_delay.set(Some(1000));
            update_lock(&file, &options);
        }
    };
    let looked = move |stat: Result<Stats>| {
        // Looked at first: with the mtime still ours, a sleep of the machine or a busy event loop did no harm.
        let over = over_threshold();
        let stat = match stat {
            Err(e) => return failed(e, over),
            Ok(stat) => stat,
        };
        if stat.mtime.date() != lock.mtime.get() {
            return set_lock_as_compromised(&file, &lock, coded("Unable to update lock within the stale threshold", "ECOMPROMISED"));
        }
        let mtime = lock.precision.mtime();
        let path = lock.lockfile_path.clone();
        let fs = options.place.fs.clone();
        let touched = move |touched: Result<()>| {
            let over = over_threshold();
            if lock.released.get() {
                return;
            }
            if let Err(e) = touched {
                return failed(e, over);
            }
            lock.mtime.set(mtime);
            lock.last_update.set(now_ms());
            lock.update_delay.set(None);
            update_lock(&file, &options);
        };
        fs.utimes(&path, mtime, Box::new(touched));
    };
    fs.stat(&lockfile, Box::new(looked));
}

fn set_lock_as_compromised(file: &str, lock: &Rc<Lock>, error: Error) {
    lock.released.set(true);
    if let Some(pending) = lock.pending.take() {
        pending.timer.clear();
    }
    LOCKS.with_borrow_mut(|l| {
        if l.get(file).is_some_and(|l| Rc::ptr_eq(l, lock)) {
            l.shift_remove(file);
        }
    });
    (lock.options.on_compromised)(&error);
}

/// What `lock` answers: lets go of it.
#[derive(Clone)]
pub struct Release {
    file: String,
    lock: Rc<Lock>,
}
impl Release {
    fn run(&self, done: Callback<()>) {
        if self.lock.released.get() {
            return done(Err(coded("Lock is already released", "ERELEASED")));
        }
        // The path is canonical already.
        unlock_with(&self.file, Place { realpath: false, ..self.lock.options.place.clone() }, done);
    }
    /// `await release()`: fails with `ERELEASED` when it was released, or lost, before.
    pub async fn release(&self) -> Result<()> {
        promised(|done| self.run(done)).await
    }
    /// `release()` of `lockSync`.
    pub fn release_sync(&self) -> Result<()> {
        at_once(|done| self.run(done))
    }
}
impl std::fmt::Debug for Release {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Release").field("file", &self.file).field("released", &self.lock.released.get()).finish()
    }
}

fn lock_with(file: &str, options: Options, done: Callback<Release>) {
    remove_locks_on_exit();
    let options = Rc::new(options);
    let place = options.place.clone();
    let resolved = move |file: Result<String>| match file.and_then(|file| Ok((file, Operation::new(&options.retries)?))) {
        Ok((file, operation)) => attempt(file, options, operation, done),
        Err(e) => done(Err(e)),
    };
    resolve_canonical_path(file, &place, Box::new(resolved));
}
fn attempt(file: String, options: Rc<Options>, operation: Operation, done: Callback<Release>) {
    let (name, with) = (file.clone(), options.clone());
    let acquired = move |acquired: Result<(i64, Precision)>| {
        let (mtime, precision) = match acquired {
            Ok(got) => got,
            Err(e) => {
                return match operation.retry(e.clone()) {
                    Some(ms) => drop(set_timeout(ms, move || attempt(file, options, operation, done))),
                    None => done(Err(operation.main_error().unwrap_or(e))),
                };
            }
        };
        let lock = Rc::new(Lock {
            lockfile_path: options.place.lockfile(&file),
            mtime: Cell::new(mtime),
            precision,
            options: options.clone(),
            last_update: Cell::new(now_ms()),
            update_delay: Cell::new(None),
            pending: RefCell::default(),
            released: Cell::new(false),
        });
        LOCKS.with_borrow_mut(|l| l.insert(file.clone(), lock.clone()));
        update_lock(&file, &options);
        done(Ok(Release { file, lock }));
    };
    let stale = with.stale;
    acquire(name, with, stale, Box::new(acquired));
}

fn unlock_with(file: &str, place: Place, done: Callback<()>) {
    let at = place.clone();
    let resolved = move |file: Result<String>| {
        let file = match file {
            Ok(file) => file,
            Err(e) => return done(Err(e)),
        };
        let Some(lock) = LOCKS.with_borrow_mut(|l| l.shift_remove(&file)) else {
            return done(Err(coded("Lock is not acquired/owned by you", "ENOTACQUIRED")));
        };
        if let Some(pending) = lock.pending.take() {
            pending.timer.clear();
        }
        lock.released.set(true);
        remove_lock(&file, &at, done);
    };
    resolve_canonical_path(file, &place, Box::new(resolved));
}

fn check_with(file: &str, (place, stale): (Place, i64), done: Callback<bool>) {
    let at = place.clone();
    let resolved = move |file: Result<String>| {
        let file = match file {
            Ok(file) => file,
            Err(e) => return done(Err(e)),
        };
        let looked = move |stat: Result<Stats>| {
            done(match stat {
                Err(e) if e.code() == Some("ENOENT") => Ok(false),
                stat => stat.map(|s| !is_stale(&s, stale)),
            })
        };
        at.fs.stat(&at.lockfile(&file), Box::new(looked));
    };
    resolve_canonical_path(file, &place, Box::new(resolved));
}

// ---------------------------------------------------------------- the package's exports

/// `toPromise(method)`.
async fn promised<T: Clone + 'static>(method: impl FnOnce(Callback<T>)) -> Result<T> {
    let settled = Deferred::new();
    let promise = settled.promise();
    method(Box::new(move |r| {
        settled.resolve(r);
    }));
    promise.await
}
/// `toSync(method)`.
fn at_once<T: 'static>(method: impl FnOnce(Callback<T>)) -> Result<T> {
    let slot = Rc::new(OnceCell::new());
    let set = slot.clone();
    method(Box::new(move |r| {
        let _ = set.set(r);
    }));
    let done = Rc::into_inner(slot).and_then(OnceCell::into_inner);
    // Only an `fs` that is no sync one leaves without an answer.
    done.unwrap_or_else(|| Err(coded("The lock was not taken with the sync api", "ESYNC")))
}
fn sync_fs(fs: Option<Rc<dyn crate::LockFs>>) -> Option<Rc<dyn crate::LockFs>> {
    Some(Rc::new(SyncFs(fs.unwrap_or_else(node_fs))))
}

/// `lock(file, options)`. `ELOCKED` when somebody holds it and no retry is left. Once begun it runs to its end, even if
/// this future is dropped: the lock is then held until exit.
pub async fn lock(file: &str, options: LockOptions) -> Result<Release> {
    promised(|done| lock_with(file, options.into(), done)).await
}
/// `unlock(file, options)`: `ENOTACQUIRED` when this process does not hold it.
pub async fn unlock(file: &str, options: UnlockOptions) -> Result<()> {
    promised(|done| unlock_with(file, options.into(), done)).await
}
/// `check(file, options)`: whether anybody holds it, a stale lock aside.
pub async fn check(file: &str, options: CheckOptions) -> Result<bool> {
    promised(|done| check_with(file, options.resolve(), done)).await
}
/// `lockSync(file, options)`, on the event loop, which refreshes the lock. Any retries are an `ESYNC` error.
pub fn lock_sync(file: &str, options: LockOptions) -> Result<Release> {
    let retries = match &options.retries {
        None | Some(Retries::Count(0)) => false,
        Some(Retries::Timeouts(all)) => !all.is_empty(),
        Some(Retries::Options(o)) => o.forever || o.retries != Some(0),
        Some(Retries::Count(_)) => true,
    };
    if retries {
        return Err(coded("Cannot use retries with the sync api", "ESYNC"));
    }
    let options = LockOptions { fs: sync_fs(options.fs), ..options };
    at_once(|done| lock_with(file, options.into(), done))
}
/// `unlockSync(file, options)`.
pub fn unlock_sync(file: &str, options: UnlockOptions) -> Result<()> {
    let options = UnlockOptions { fs: sync_fs(options.fs), ..options };
    at_once(|done| unlock_with(file, options.into(), done))
}
/// `checkSync(file, options)`.
pub fn check_sync(file: &str, options: CheckOptions) -> Result<bool> {
    let options = CheckOptions { fs: sync_fs(options.fs), ..options };
    at_once(|done| check_with(file, options.resolve(), done))
}

// ---------------------------------------------------------------- signal-exit

fn remove_locks() {
    let all = LOCKS.with_borrow(Clone::clone);
    for (file, lock) in all {
        let place = &lock.options.place;
        let _ = place.fs.rmdir_sync(&place.lockfile(&file));
    }
}
/// The signals `signal-exit` 3 listens to: those that end a process.
const FATAL: [&str; 16] = [
    "SIGABRT", "SIGALRM", "SIGHUP", "SIGINT", "SIGTERM", "SIGVTALRM", "SIGXCPU", "SIGXFSZ", "SIGUSR2", "SIGTRAP", "SIGSYS", "SIGQUIT", "SIGIO",
    "SIGPOLL", "SIGPWR", "SIGSTKFLT",
];
fn remove_locks_on_exit() {
    thread_local!(static ON: Cell<bool> = const { Cell::new(false) });
    if ON.replace(true) {
        return;
    }
    process::on_exit(|_| remove_locks());
    let listening: Rc<RefCell<Vec<rt::events::Subscription>>> = Rc::default();
    let mut numbers: Vec<i32> = Vec::new();
    for signal in FATAL.iter().filter_map(|name| Signal::from_name(name)) {
        if numbers.contains(&signal.number()) {
            continue;
        }
        numbers.push(signal.number());
        let all = listening.clone();
        let ended = move |signal: Signal| {
            // With another listener it is that one's to say whether the process ends.
            if process::signal_listener_count(signal) == 1 {
                all.take().iter().for_each(|s| s.off());
                remove_locks();
                let _ = process::kill(process::pid(), signal);
            }
        };
        listening.borrow_mut().extend(process::on_signal(signal, ended));
    }
}

/// See `testing::tick`.
pub(crate) fn tick(ms: i64) {
    let end = now_ms() + ms;
    loop {
        let next = LOCKS.with_borrow(|l| {
            let due = |lock: &Rc<Lock>| lock.pending.borrow().as_ref().map(|p| p.due);
            let all = l.iter().filter_map(|(file, lock)| Some((due(lock)?, file.clone(), lock.clone())));
            all.filter(|(due, ..)| *due <= end).min_by_key(|(due, ..)| *due)
        });
        let Some((due, file, lock)) = next else { break };
        if let Some(pending) = &*lock.pending.borrow() {
            pending.timer.clear();
        }
        TICKING.set(Some(due));
        refresh(&file, lock);
    }
    TICKING.set(None);
}
