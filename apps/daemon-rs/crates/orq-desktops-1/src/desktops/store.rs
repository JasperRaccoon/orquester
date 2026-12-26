//! Port of apps/daemon/src/desktops/store.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::{DesktopRecord, DesktopsFile, RecentLaunchRecord};
use rt::Promise;
use rt::console::{Logger, console};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What the store writes: the live records and the recent launches, read when the write RUNS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopsSnapshot {
    pub desktops: Vec<DesktopRecord>,
    /// projectPath → launches, newest first.
    pub recent: IndexMap<String, Vec<RecentLaunchRecord>>,
}

#[derive(Clone)]
pub struct DesktopStoreOptions {
    /// `<appdir>/daemon/desktops.json`.
    pub file: String,
    /// Its `warn` and `error`; default the console.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The tolerant `desktops.json` (desktop spec §9), on the saved-prompts model:
///
/// - a missing file is an empty index that loaded cleanly;
/// - a file whose OUTER shape does not parse is moved aside to `desktops.json.corrupt-<stamp>` and the store is read-only until the next boot,
///   so nothing is ever written where the user's records may have been;
/// - a file that cannot be read at all (permissions, I/O) is neither moved nor written over: read-only too;
/// - records and top-level keys this build cannot use are kept verbatim and written back by every write;
/// - writes are chained and atomic (temp file + rename, 0600), and each one serializes the snapshot when it runs, so the last write always
///   carries the latest state.
///
/// `loaded` is false after any read failure: the manager then never reaps a live desktop session it cannot find a record for (the sessions
/// index's rule).
pub struct DesktopStore {
    file: String,
    logger: Rc<dyn Logger>,
    writes: RefCell<Promise<()>>,
    rejected: RefCell<Vec<Value>>,
    extra: RefCell<Map<String, Value>>,
    recent_rejected: RefCell<IndexMap<String, Vec<Value>>>,
    snapshot: RefCell<Option<Rc<dyn Fn() -> DesktopsSnapshot>>>,
    read_only_reason: RefCell<Option<String>>,
    loaded: Cell<bool>,
}
impl DesktopStore {
    /// A store that has read nothing yet.
    pub fn new(options: DesktopStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            file: options.file,
            logger: options.logger.unwrap_or_else(console),
            writes: RefCell::new(Promise::resolved(())),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            recent_rejected: RefCell::default(),
            snapshot: RefCell::default(),
            read_only_reason: RefCell::default(),
            loaded: Cell::new(false),
        })
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.read_only_reason.borrow().clone()
    }

    /// The index was read cleanly (or did not exist).
    pub fn loaded(&self) -> bool {
        self.loaded.get()
    }

    /// Read the index; never fails. The records returned are the usable ones.
    pub async fn load(&self) -> DesktopsFile {
        todo!()
    }

    /// Ids of the records kept verbatim because this build cannot read them.
    pub fn rejected_ids(&self) -> Vec<String> {
        todo!()
    }

    /// The state every write serializes (set once by the manager; hold only a `Weak` of it there).
    pub fn set_snapshot(&self, snapshot: Rc<dyn Fn() -> DesktopsSnapshot>) {
        *self.snapshot.borrow_mut() = Some(snapshot);
    }

    /// Queue a write of the current snapshot. Never fails (a failure is logged); it runs even when the promise is dropped.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }
}
