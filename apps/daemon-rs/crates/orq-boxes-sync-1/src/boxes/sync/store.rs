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
    BOX_CONFIG_CHANGES_VERSION, BOX_SYNC_BASELINE_ENTRY_SCHEMA, BOX_SYNC_BASELINE_SCHEMA, BOX_SYNC_BASELINE_VERSION, BoxSyncBaselineEntry,
    StoredBoxConfigChangeSet, box_config_changes_path, box_sync_baseline_path, parse_box_config_changes_store,
};
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions};
use rt::path::posix::dirname;
use rt::promise::Promise;
use rt::time::Timer;
use rt::{Result, json::Value};
use serde_json::Map;
use std::cell::RefCell;
use std::rc::Rc;

pub const DECIDED_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const MAX_DECIDED_SETS: usize = 500;

const DECIDED_STATES: [&str; 3] = ["approved", "denied", "stale"];

/// `value` is asked for once the file is open.
async fn write_json_atomic(path: &str, value: impl FnOnce() -> Value) -> Result<()> {
    rt::fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let tmp = format!("{path}.{}.{}.tmp", rt::process::pid(), rt::crypto::random_uuid());
    let written = async {
        let handle = rt::fs::open_with_mode(&tmp, "w", 0o600).await?;
        let filled = async {
            handle.write_file(format!("{}\n", rt::json::stringify_pretty(&value(), 2))).await?;
            handle.sync().await
        }
        .await;
        handle.close().await?;
        filled?;
        rt::fs::rename(&tmp, path).await
    }
    .await;
    if written.is_err() {
        let _ = rt::fs::rm(&tmp, RmOptions::FORCE).await;
    }
    written
}

/// The parsed file; `None` when it is missing or not JSON (an empty store; the next write replaces it).
async fn read_json(path: &str) -> Option<Value> {
    rt::json::parse(&rt::fs::read_file_to_string(path).await.ok()?).ok()
}

/// `Date.parse(set.decidedAt ?? set.createdAt)`.
fn decided_ms(set: &SharedChangeSet) -> f64 {
    let set = set.borrow();
    rt::date::parse(set.decided_at.as_ref().and_then(Option::as_ref).unwrap_or(&set.created_at))
}

fn is_decided(set: &SharedChangeSet) -> bool {
    DECIDED_STATES.contains(&set.borrow().state.as_str())
}

/// Runs `write` once the writes before it are over, and makes it the last of them.
fn after_writes(writes: &RefCell<Promise<()>>, write: impl Future<Output = Result<()>> + 'static) -> Promise<Result<()>> {
    let before = writes.borrow().clone();
    let write = rt::spawn(async move {
        before.await;
        write.await
    });
    let done = write.clone();
    let tail = rt::spawn(async move {
        let _ = done.await;
    });
    writes.replace(tail);
    write
}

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
    /// Read the file once (concurrent callers share the read, and its failure; the next call after a failure reads again).
    pub fn load(self: &Rc<Self>) -> Promise<Result<()>> {
        let loading = self.loading.borrow().clone();
        if let Some(loading) = loading {
            return loading;
        }
        let this = self.clone();
        let loading = rt::spawn(async move {
            let read = this.read().await;
            if read.is_err() {
                this.loading.replace(None);
            }
            read
        });
        self.loading.replace(Some(loading.clone()));
        loading
    }
    async fn read(&self) -> Result<()> {
        let text = match rt::fs::read_file_to_string(&self.path).await {
            Ok(text) => Some(text),
            Err(error) if error.code() == Some("ENOENT") => None,
            Err(error) => return Err(error),
        };
        let mut value = Value::Object(Map::new());
        if let Some(text) = text {
            match rt::json::parse(&text) {
                Ok(parsed) => value = parsed,
                // Not JSON: keep it aside for the owner instead of overwriting it with the next write.
                Err(_) => {
                    let aside = format!("{}.unreadable-{}", self.path, rt::num::to_string((self.now)().get_time()));
                    let _ = rt::fs::rename(&self.path, &aside).await;
                }
            }
        }
        let parsed = parse_box_config_changes_store(Some(&value));
        self.envelope.replace(parsed.envelope);
        self.sets.replace(parsed.sets.into_iter().map(|set| Rc::new(RefCell::new(set))).collect());
        self.unreadable.replace(parsed.unreadable);
        Ok(())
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
        self.load().await?;
        self.sets.borrow_mut().push(Rc::new(RefCell::new(set)));
        self.save().await
    }
    /// Replace a set (same id) and persist.
    pub async fn update(self: &Rc<Self>, set: SharedChangeSet) -> Result<()> {
        self.load().await?;
        {
            let mut sets = self.sets.borrow_mut();
            let id = set.borrow().id.clone();
            let index = sets.iter().position(|entry| entry.borrow().id == id);
            match index.and_then(|index| sets.get_mut(index)) {
                Some(entry) => *entry = set,
                None => sets.push(set),
            }
        }
        self.save().await
    }
    /// Persist (serialized; decided sets past retention are dropped first, before this returns). The promise is this write's.
    pub fn save(self: &Rc<Self>) -> Promise<Result<()>> {
        let cutoff = (self.now)().get_time() - DECIDED_RETENTION_MS as f64;
        let sets = self.list();
        let mut keep_decided: Vec<SharedChangeSet> = sets.iter().filter(|set| is_decided(set) && decided_ms(set) >= cutoff).cloned().collect();
        rt::sort::sort_by_num(&mut keep_decided, |a, b| decided_ms(b) - decided_ms(a));
        keep_decided.truncate(MAX_DECIDED_SETS);
        let kept = |set: &SharedChangeSet| !is_decided(set) || keep_decided.iter().any(|keep| Rc::ptr_eq(keep, set));
        let sets: Vec<SharedChangeSet> = sets.into_iter().filter(kept).collect();
        self.sets.replace(sets.clone());
        let mut value = self.envelope.borrow().clone();
        value.insert("version".to_owned(), BOX_CONFIG_CHANGES_VERSION.into());
        let (path, unreadable) = (self.path.clone(), self.unreadable.borrow().clone());
        after_writes(&self.writes, async move {
            // The sets as they are when the file is written, as TS's shared objects are.
            let value = || {
                let changes = sets.iter().map(|set| rt::json::to_value(&*set.borrow())).chain(unreadable).collect();
                value.insert("changes".to_owned(), Value::Array(changes));
                Value::Object(value)
            };
            write_json_atomic(&path, value).await
        })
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
        let known = self.maps.borrow().get(box_id).cloned();
        if let Some(known) = known {
            return known;
        }
        let mut map = IndexMap::new();
        let value = read_json(&box_sync_baseline_path(&self.appdir, box_id)).await.filter(|value| !value.is_null());
        let parsed = BOX_SYNC_BASELINE_SCHEMA.safe_parse(&value.unwrap_or_else(|| Value::Object(Map::new())));
        if let Ok(parsed) = parsed {
            for (path, entry) in parsed.get("entries").and_then(Value::as_object).into_iter().flatten() {
                if let Ok(entry) = BOX_SYNC_BASELINE_ENTRY_SCHEMA.safe_parse_as(entry) {
                    map.insert(path.clone(), entry);
                }
            }
        }
        // A concurrent get() may have filled it meanwhile; keep the first.
        self.maps.borrow_mut().entry(box_id.to_owned()).or_insert_with(|| Rc::new(RefCell::new(map))).clone()
    }
    /// The box's map changed: write it after the delay.
    pub fn mark_dirty(self: &Rc<Self>, box_id: &str) {
        self.dirty.borrow_mut().insert(box_id.to_owned());
        if self.timer.borrow().is_some() {
            return;
        }
        let this = self.clone();
        let timer = rt::time::set_timeout(self.delay_ms, move || {
            this.timer.take();
            this.flush().detach();
        });
        self.timer.replace(Some(timer.unref()));
    }
    /// Write every dirty baseline now.
    pub fn flush(self: &Rc<Self>) -> Promise<Result<()>> {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        let (this, box_ids) = (self.clone(), self.dirty.take());
        after_writes(&self.writes, async move {
            for box_id in box_ids {
                let map = this.maps.borrow().get(&box_id).cloned();
                let Some(map) = map else { continue };
                let entries = rt::json::to_value(&*map.borrow());
                let value = || serde_json::json!({ "version": BOX_SYNC_BASELINE_VERSION, "entries": entries });
                write_json_atomic(&box_sync_baseline_path(&this.appdir, &box_id), value).await?;
            }
            Ok(())
        })
    }
    /// Drop a box's baseline (its box is gone).
    pub async fn forget(&self, box_id: &str) -> Result<()> {
        self.maps.borrow_mut().shift_remove(box_id);
        self.dirty.borrow_mut().shift_remove(box_id);
        let writes = self.writes.borrow().clone();
        writes.await;
        rt::fs::rm(&box_sync_baseline_path(&self.appdir, box_id), RmOptions::FORCE).await
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
