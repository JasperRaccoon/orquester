//! Port of apps/daemon/src/usage-state.ts
//!
//! The Claude usage sources' persisted state (`<appdir>/daemon/usage-state.json`, 0600): per source, the last good reading and when
//! the rate-limited usage endpoint was last asked. A daemon restart then shows the last numbers at once and waits out the endpoint's
//! window instead of asking it again straight into a 429.
//!
//! A cache, never an authority: a file that cannot be read or parsed is started over (a corrupt one is moved aside), an entry that
//! does not parse is dropped, and a failed write only costs the next restart its head start.
use crate::usage_sources::{ClaudeUsageRecord, ClaudeUsageStateStore};
use indexmap::IndexMap;
use rt::Promise;
use rt::console::Logger;
use rt::time::Timer;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const VERSION: i64 = 1;
/// Coalesce a burst of readings into one write.
const WRITE_DELAY_MS: i64 = 2_000;
/// Bounded: one entry per account home that ever had a source.
const MAX_ENTRIES: usize = 128;

/// `usage-state.json`.
pub struct UsageStateFile {
    /// For the delayed write.
    me: Weak<Self>,
    file: String,
    logger: Rc<dyn Logger>,
    /// Newest last.
    records: RefCell<IndexMap<String, ClaudeUsageRecord>>,
    timer: RefCell<Option<Timer>>,
    /// The tail of the writes. Never fails.
    writing: RefCell<Promise<()>>,
}

impl UsageStateFile {
    /// Empty until [`UsageStateFile::load`]. `logger`: the console when `None`.
    pub fn new(file: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            file: file.into(),
            logger: logger.unwrap_or_else(rt::console::console),
            records: RefCell::default(),
            timer: RefCell::default(),
            writing: RefCell::new(Promise::resolved(())),
        })
    }

    /// Read the file. Never fails: anything unreadable starts over.
    pub async fn load(&self) {
        todo!()
    }

    /// Write now what is pending (the daemon's stop).
    pub async fn flush(&self) {
        todo!()
    }
}

impl ClaudeUsageStateStore for UsageStateFile {
    fn get(&self, key: &str) -> Option<ClaudeUsageRecord> {
        self.records.borrow().get(key).cloned()
    }
    /// Kept as the newest, dropping the oldest past the cap, and written after a short delay.
    fn set(&self, key: &str, record: ClaudeUsageRecord) {
        todo!()
    }
}
