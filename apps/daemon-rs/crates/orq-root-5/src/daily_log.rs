//! Port of apps/daemon/src/daily-log.ts
//!
//! The daemon's request log: one file per local day (`daily_log_file`), rolled over at local midnight and when a file reaches its size
//! cap, with files older than the retention deleted at boot and after every midnight.
//!
//! The logger writes one whole line per `write` call, and a rollover happens only between calls: the next line goes to a freshly opened
//! file while the previous stream is ended, which flushes what it still queues, so no line is split or lost. The day is checked on every
//! write, so a clock that jumps (or a host that slept through midnight) never logs into yesterday's file; the timer only makes a quiet
//! daemon prune on time.
use rt::fs::WriteStream;
use rt::{Error, Promise};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// A day's file is cut at this size and continued in `<day>.<n>.log`.
const DAILY_LOG_MAX_BYTES: i64 = 64 * 1024 * 1024;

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
    pub on_error: Option<Rc<dyn Fn(&Error)>>,
}
impl DailyLogOptions {
    /// Only the logs directory, everything else by default.
    pub fn new(logs_dir: Rc<dyn Fn() -> String>) -> Self {
        Self { logs_dir, retention_days: None, max_bytes: None, clock: None, on_error: None }
    }
}

/// The daily log. Its timer and prunes hold it weakly.
pub struct DailyLogStream {
    me: Weak<DailyLogStream>,
    logs_dir: Rc<dyn Fn() -> String>,
    retention_days: i64,
    max_bytes: i64,
    clock: Rc<dyn DailyLogClock>,
    on_error: Rc<dyn Fn(&Error)>,
    stream: RefCell<Option<WriteStream>>,
    day: RefCell<String>,
    part: Cell<i64>,
    bytes: Cell<i64>,
    day_ends_at: Cell<i64>,
    timer: RefCell<Option<DailyLogTimer>>,
    closed: Cell<bool>,
    /// Streams being ended, and the prune in flight: what `settled` and `close` wait for.
    pending: Rc<RefCell<Vec<Promise<()>>>>,
}

impl DailyLogStream {
    /// Opens today's file, starts a prune and arms the midnight timer.
    pub fn new(options: DailyLogOptions) -> Rc<Self> {
        todo!()
    }

    /// The file lines are written to now; "" once closed.
    pub fn path(&self) -> String {
        todo!()
    }

    /// Writes one whole line; false once closed or when the file's buffer is full.
    pub fn write(&self, chunk: &str) -> bool {
        todo!()
    }

    /// Resolves once ended files are flushed and the last prune finished.
    pub async fn settled(&self) {
        todo!()
    }

    /// Ends the file; later writes are dropped.
    pub async fn close(&self) {
        todo!()
    }

    /// Delete daily files from before the retention window (today and the last N days are kept).
    pub async fn prune(&self) {
        todo!()
    }
}
