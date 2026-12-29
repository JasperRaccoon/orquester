//! Port of apps/daemon/src/daily-log.ts
//!
//! The daemon's request log: one file per local day (`daily_log_file`), rolled over at local midnight and when a file reaches its size
//! cap, with files older than the retention deleted at boot and after every midnight.
//!
//! The logger writes one whole line per `write` call, and a rollover happens only between calls: the next line goes to a freshly opened
//! file while the previous stream is ended, which flushes what it still queues, so no line is split or lost. The day is checked on every
//! write, so a clock that jumps (or a host that slept through midnight) never logs into yesterday's file; the timer only makes a quiet
//! daemon prune on time.
use orq_config_3::config_pkg::{DAILY_LOG_RETENTION_DAYS, daily_log_file, local_date_stamp, parse_daily_log_file_name};
use rt::date::Date;
use rt::fs::{self, MkdirOptions, WriteStream, WriteStreamOptions, create_write_stream, sync};
use rt::{Deferred, Error, Promise, Result, path};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// A day's file is cut at this size and continued in `<day>.<n>.log`.
const DAILY_LOG_MAX_BYTES: i64 = 64 * 1024 * 1024;
/// A failed file is opened again this long after its last open; lines in between are dropped.
const DAILY_LOG_REOPEN_MS: i64 = 30_000;

/// A pending timer of a [`DailyLogClock`]; only the clock that made it knows what it holds.
pub type DailyLogTimer = Rc<dyn Any>;

/// The stream's clock.
pub trait DailyLogClock {
    fn now(&self) -> i64;
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> DailyLogTimer;
    fn clear_timeout(&self, handle: &DailyLogTimer);
}

/// The real clock; its timers never keep the daemon alive.
struct SystemClock;
impl DailyLogClock for SystemClock {
    fn now(&self) -> i64 {
        rt::time::now_ms()
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> DailyLogTimer {
        Rc::new(rt::time::set_timeout(ms, f).unref())
    }
    fn clear_timeout(&self, handle: &DailyLogTimer) {
        if let Some(timer) = handle.downcast_ref::<rt::time::Timer>() {
            timer.clear();
        }
    }
}

/// Hears of a failure the log outlives.
pub type DailyLogErrorHandler = Rc<dyn Fn(&Error)>;

/// What [`DailyLogStream::new`] takes.
#[derive(Clone)]
pub struct DailyLogOptions {
    /// Read at every open, so a changed logs directory takes effect at the next rollover.
    pub logs_dir: Rc<dyn Fn() -> String>,
    /// `DAILY_LOG_RETENTION_DAYS` when `None`.
    pub retention_days: Option<i64>,
    /// 64 MiB when `None`.
    pub max_bytes: Option<i64>,
    pub clock: Option<Rc<dyn DailyLogClock>>,
    /// A file that cannot be opened, written or pruned (the daemon keeps running). `console.error("[daily-log]", error)` when `None`.
    pub on_error: Option<DailyLogErrorHandler>,
}
impl DailyLogOptions {
    /// Only the logs directory, everything else by default.
    pub fn new(logs_dir: Rc<dyn Fn() -> String>) -> Self {
        Self { logs_dir, retention_days: None, max_bytes: None, clock: None, on_error: None }
    }
}

/// The first moment of the local day `days` after the one of `ms`.
fn local_midnight(ms: i64, days: i64) -> Date {
    let date = Date::from_ms(ms);
    Date::local(date.get_full_year(), date.get_month(), date.get_date() + days, 0, 0, 0, 0)
}

/// The first moment of the local day after `ms`.
fn next_local_midnight(ms: i64) -> i64 {
    local_midnight(ms, 1).get_time() as i64
}

/// The daily log. Its timer holds it weakly.
pub struct DailyLogStream {
    me: Weak<DailyLogStream>,
    logs_dir: Rc<dyn Fn() -> String>,
    retention_days: i64,
    max_bytes: i64,
    clock: Rc<dyn DailyLogClock>,
    on_error: DailyLogErrorHandler,
    stream: RefCell<Option<WriteStream>>,
    day: RefCell<String>,
    part: Cell<i64>,
    bytes: Cell<i64>,
    opened_at: Cell<i64>,
    day_ends_at: Cell<i64>,
    timer: RefCell<Option<DailyLogTimer>>,
    closed: Cell<bool>,
    /// Streams being ended, and the prune in flight: what `settled` and `close` wait for.
    pending: Rc<RefCell<Vec<Promise<()>>>>,
}

impl DailyLogStream {
    /// Opens today's file, starts a prune and arms the midnight timer.
    pub fn new(options: DailyLogOptions) -> Rc<Self> {
        let this = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            logs_dir: options.logs_dir,
            retention_days: options.retention_days.unwrap_or(DAILY_LOG_RETENTION_DAYS),
            max_bytes: options.max_bytes.unwrap_or(DAILY_LOG_MAX_BYTES),
            clock: options.clock.unwrap_or_else(|| Rc::new(SystemClock)),
            on_error: options.on_error.unwrap_or_else(|| Rc::new(|error| rt::console::error(&format!("[daily-log] {error:?}")))),
            stream: RefCell::default(),
            day: RefCell::default(),
            part: Cell::new(0),
            bytes: Cell::new(0),
            opened_at: Cell::new(0),
            day_ends_at: Cell::new(0),
            timer: RefCell::default(),
            closed: Cell::new(false),
            pending: Rc::default(),
        });
        this.open(this.clock.now(), false);
        this.track_prune();
        this.schedule();
        this
    }

    /// The file lines are written to now; "" once closed.
    pub fn path(&self) -> String {
        self.stream.borrow().as_ref().map(|stream| stream.path().to_owned()).unwrap_or_default()
    }

    /// Writes one whole line; false once closed or when the file's buffer is full.
    pub fn write(&self, chunk: &str) -> bool {
        if self.closed.get() {
            return false;
        }
        let now = self.clock.now();
        let size = chunk.len() as i64;
        if now >= self.day_ends_at.get() {
            self.rollover(now, false);
        } else if self.stream.borrow().as_ref().is_some_and(|stream| stream.destroyed()) {
            // An error destroys the stream. Either way of a clock that jumps counts as time passed.
            if (now - self.opened_at.get()).abs() < DAILY_LOG_REOPEN_MS {
                return false;
            }
            self.open(now, false);
        } else if self.bytes.get() > 0 && self.bytes.get() + size > self.max_bytes {
            self.rollover(now, true);
        }
        self.bytes.set(self.bytes.get() + size);
        let stream = self.stream.borrow().clone();
        stream.is_some_and(|stream| stream.write(chunk))
    }

    /// Resolves once ended files are flushed and the last prune finished.
    pub async fn settled(&self) {
        loop {
            let pending = self.pending.borrow().clone();
            if pending.is_empty() {
                return;
            }
            futures::future::join_all(pending).await;
        }
    }

    /// Ends the file; later writes are dropped.
    pub async fn close(&self) {
        if self.closed.replace(true) {
            return self.settled().await;
        }
        let timer = self.timer.take();
        if let Some(timer) = timer {
            self.clock.clear_timeout(&timer);
        }
        let stream = self.stream.take();
        if let Some(stream) = stream {
            self.track(Self::end(stream));
        }
        self.settled().await;
    }

    /// Delete daily files from before the retention window (today and the last N days are kept).
    pub async fn prune(&self) {
        let cutoff = local_date_stamp(&local_midnight(self.clock.now(), -self.retention_days));
        let dir = (self.logs_dir)();
        let names = match fs::readdir(&dir).await {
            Ok(names) => names,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    (self.on_error)(&error);
                }
                return;
            }
        };
        for name in names {
            if parse_daily_log_file_name(&name).is_none_or(|parsed| parsed.day >= cutoff) {
                continue;
            }
            if let Err(error) = fs::unlink(&path::join(&[&dir, &name])).await
                && error.code() != Some("ENOENT")
            {
                (self.on_error)(&error);
            }
        }
    }

    /// `void this.prune()`, tracked.
    fn track_prune(&self) {
        if let Some(this) = self.me.upgrade() {
            self.track(async move { this.prune().await });
        }
    }

    /// Opens the file for the day of `now`: the day's last part (a daemon that ran earlier today continues it), or after a size rollover
    /// the next one, skipping any part already at the cap.
    fn open(&self, now: i64, next_part: bool) {
        let dir = (self.logs_dir)();
        let date = Date::from_ms(now);
        let day = local_date_stamp(&date);
        let mut part = if next_part && day == *self.day.borrow() { self.part.get() + 1 } else { 0 };
        match sync::mkdir(&dir, MkdirOptions::RECURSIVE).and_then(|_| last_part(&dir, &day)) {
            Ok(last) => part = part.max(last),
            Err(error) => (self.on_error)(&error),
        }
        let mut bytes = size_of(&daily_log_file(&dir, &date, part));
        while bytes >= self.max_bytes {
            part += 1;
            bytes = size_of(&daily_log_file(&dir, &date, part));
        }
        let stream = create_write_stream(&daily_log_file(&dir, &date, part), WriteStreamOptions { flags: Some("a"), ..Default::default() });
        let on_error = self.on_error.clone();
        stream.on_error(move |error| on_error(error));
        self.stream.replace(Some(stream));
        self.day.replace(day);
        self.part.set(part);
        self.bytes.set(bytes);
        self.opened_at.set(now);
        self.day_ends_at.set(next_local_midnight(now));
    }

    fn rollover(&self, now: i64, for_size: bool) {
        let previous = self.stream.borrow().clone();
        self.open(now, for_size);
        if let Some(previous) = previous {
            self.track(Self::end(previous));
        }
    }

    fn schedule(&self) {
        if self.closed.get() {
            return;
        }
        let now = self.clock.now();
        let me = self.me.clone();
        let on_midnight = move || {
            if let Some(this) = me.upgrade() {
                this.on_midnight();
            }
        };
        let timer = self.clock.set_timeout(Box::new(on_midnight), (next_local_midnight(now) - now).max(0));
        self.timer.replace(Some(timer));
    }

    fn on_midnight(&self) {
        self.timer.replace(None);
        if self.closed.get() {
            return;
        }
        let now = self.clock.now();
        if now >= self.day_ends_at.get() {
            self.rollover(now, false);
        }
        self.track_prune();
        self.schedule();
    }

    /// Ends `stream` and waits for its last byte (or its failure).
    async fn end(stream: WriteStream) {
        if stream.destroyed() {
            return;
        }
        let ended = Deferred::new();
        let (failed, finished) = (ended.clone(), ended.clone());
        stream.once_error(move |_| {
            failed.resolve(());
        });
        stream.end_cb(move |_| {
            finished.resolve(());
        });
        ended.promise().await;
    }

    /// Runs `work` now and keeps it in `pending` until it is done.
    fn track(&self, work: impl Future<Output = ()> + 'static) {
        let (done, pending) = (Deferred::new(), self.pending.clone());
        pending.borrow_mut().push(done.promise());
        rt::spawn(async move {
            work.await;
            pending.borrow_mut().retain(|other| !other.ptr_eq(&done.promise()));
            done.resolve(());
        })
        .detach();
    }
}

fn last_part(dir: &str, day: &str) -> Result<i64> {
    let parts = sync::readdir(dir)?.into_iter().filter_map(|name| parse_daily_log_file_name(&name));
    Ok(parts.filter(|parsed| parsed.day == day).map(|parsed| parsed.part).fold(0, i64::max))
}

fn size_of(path: &str) -> i64 {
    sync::stat(path).map_or(0, |stats| stats.size)
}

#[cfg(test)]
#[path = "daily_log_test.rs"]
mod daily_log_test;
