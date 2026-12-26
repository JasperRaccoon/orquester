//! Port of apps/daemon/src/boxes/sync/store.ts
//!
//! Config sync, persistence:
//!
//! - [`BoxConfigChangeStore`]: `config-changes.json` (`box_config_changes_path`), the box → host change sets. Tolerant
//!   (`parse_box_config_changes_store`): unknown fields, states and unreadable entries survive every rewrite. Written atomically, mode 0600;
//!   decided sets are kept for [`DECIDED_RETENTION_MS`] (at most [`MAX_DECIDED_SETS`]).
//! - [`BoxSyncBaselines`]: `boxes/sync/<boxId>.json` (`box_sync_baseline_path`), what sync last agreed with each box per host path. A
//!   disposable cache: a lost or unreadable one only means the host wins where the two sides differ, and that box-only files become pending.
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{
    BOX_CONFIG_CHANGES_VERSION, BOX_SYNC_BASELINE_VERSION, BoxSyncBaselineEntry, StoredBoxConfigChangeSet, box_config_changes_path,
    box_sync_baseline_path, parse_box_config_changes_store,
};
use rt::date::Date;
use rt::promise::Promise;
use rt::time::Timer;
use rt::{Result, json::Value};
use serde_json::Map;
use std::cell::RefCell;
use std::rc::Rc;

pub const DECIDED_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const MAX_DECIDED_SETS: usize = 500;

/// A set as the store holds it. As with the TS object, a holder changes it in place and then persists it ([`BoxConfigChangeStore::update`] or
/// [`BoxConfigChangeStore::save`]); two are the same set by `Rc::ptr_eq`. Never keep a borrow across an `.await`.
pub type SharedChangeSet = Rc<RefCell<StoredBoxConfigChangeSet>>;

/// The change sets of every box.
pub struct BoxConfigChangeStore {
    path: String,
    now: Rc<dyn Fn() -> Date>,
    envelope: RefCell<Map<String, Value>>,
    sets: RefCell<Vec<SharedChangeSet>>,
    unreadable: RefCell<Vec<Value>>,
    /// The tail of the writes, failed ones included.
    writes: RefCell<Promise<()>>,
    loading: RefCell<Option<Promise<Result<()>>>>,
}
impl BoxConfigChangeStore {
    /// `now` defaults to the clock. Reads nothing yet.
    pub fn new(appdir: &str, now: Option<Rc<dyn Fn() -> Date>>) -> Rc<Self> {
        Rc::new(Self {
            path: box_config_changes_path(appdir),
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            envelope: RefCell::new(Map::from_iter([("version".to_owned(), BOX_CONFIG_CHANGES_VERSION.into())])),
            sets: RefCell::default(),
            unreadable: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            loading: RefCell::default(),
        })
    }
    /// Read the file once (concurrent callers share the read, and its failure).
    pub fn load(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }
    /// Every set, in file order.
    pub fn list(&self) -> Vec<SharedChangeSet> {
        self.sets.borrow().clone()
    }
    /// The set with that id.
    pub fn get(&self, id: &str) -> Option<SharedChangeSet> {
        self.sets.borrow().iter().find(|set| set.borrow().id == id).cloned()
    }
    /// Pending sets of a box.
    pub fn pending(&self, box_id: &str) -> Vec<SharedChangeSet> {
        let is_pending = |set: &&SharedChangeSet| {
            let set = set.borrow();
            set.box_id == box_id && set.state == "pending"
        };
        self.sets.borrow().iter().filter(is_pending).cloned().collect()
    }
    /// Append a set and persist.
    pub async fn add(self: &Rc<Self>, set: StoredBoxConfigChangeSet) -> Result<()> {
        todo!()
    }
    /// Replace a set (same id) and persist.
    pub async fn update(self: &Rc<Self>, set: SharedChangeSet) -> Result<()> {
        todo!()
    }
    /// Persist (serialized; decided sets past retention are dropped first, before this returns). The promise is this write's.
    pub fn save(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }
}

/// One box's baselines by host path. A pass holds it and changes it as it goes. Never keep a borrow across an `.await`.
pub type SharedBaselines = Rc<RefCell<IndexMap<String, BoxSyncBaselineEntry>>>;

/// Per-box baselines, loaded lazily and written after a short delay (and on [`BoxSyncBaselines::flush`]).
pub struct BoxSyncBaselines {
    appdir: String,
    delay_ms: i64,
    maps: RefCell<IndexMap<String, SharedBaselines>>,
    dirty: RefCell<IndexSet<String>>,
    timer: RefCell<Option<Timer>>,
    /// The tail of the writes, failed ones included.
    writes: RefCell<Promise<()>>,
}
impl BoxSyncBaselines {
    /// Written a second after a change.
    pub fn new(appdir: &str) -> Rc<Self> {
        Self::with_delay(appdir, 1000)
    }
    /// Written `delay_ms` after a change.
    pub fn with_delay(appdir: &str, delay_ms: i64) -> Rc<Self> {
        Rc::new(Self {
            appdir: appdir.to_owned(),
            delay_ms,
            maps: RefCell::default(),
            dirty: RefCell::default(),
            timer: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
        })
    }
    /// The box's map: the same one to every caller until [`BoxSyncBaselines::forget`]. An unreadable file reads as empty.
    pub async fn get(&self, box_id: &str) -> SharedBaselines {
        todo!()
    }
    /// The box's map changed: write it after the delay.
    pub fn mark_dirty(self: &Rc<Self>, box_id: &str) {
        todo!()
    }
    /// Write every dirty baseline now.
    pub fn flush(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }
    /// Drop a box's baseline (its box is gone).
    pub async fn forget(&self, box_id: &str) -> Result<()> {
        todo!()
    }
}
