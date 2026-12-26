//! Port of apps/daemon/src/boxes/service/store.ts
//!
//! The plugin's two files (spec §12): `boxes.json` (box records and the non-secret settings) and `box-secrets.json` (provider
//! credentials, Tailscale credentials, Windows passwords; mode 0600).
//!
//! - **Tolerant.** Each file is kept as the JSON object it was read as, and every change edits that object, so unknown top-level
//!   fields, unknown record fields and whole records this build cannot parse (a newer build's) are written back untouched. Readers
//!   parse one record or section at a time; one that does not parse is skipped, never dropped.
//! - **Serialized and atomic.** Every change runs in one queue against a copy of the current state, is written with temp + rename,
//!   and only then becomes the state in memory. A failed write changes nothing (the caller sees the error: a box is never created
//!   without its record).
//! - **Durable.** The temp file and then its directory are fsynced around the rename: a record written before a provider call must
//!   survive a power cut right after it.
//! - **Corrupt files** (not JSON, not an object) are moved aside to `.corrupt-<stamp>` and the store starts empty, logged. A file
//!   that cannot even be read, or a corrupt one that cannot be moved, is never written over: every change answers 503 until the daemon
//!   restarts with it fixed. A boxes.json moved aside keeps its installation id when it can still be read out of the text, and pauses
//!   orphan destruction for [`ORPHAN_SWEEP_PAUSE_MS`]: the boxes whose records were in that file must not be swept as orphans while
//!   someone can still look at it.
//! - **Installation id.** One per appdir (`BOX_INSTALLATION_ID_PATTERN`), made on the first box created
//!   ([`BoxStore::ensure_installation_id`]); a store without one is from an older build.
//!
//! Secret values never appear in a log line or an error message from this module.
//!
//! An async TS method queues its change when it is called; here that happens at the first poll. A caller that does not await one at
//! once starts it with `rt::spawn`.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{
    BOX_SECRETS_VERSION, BOXES_STORE_VERSION, BlacksmithSettings, BoxConnectionSettings, BoxProviderSettings, StoredBox, box_secrets_path, boxes_store_path,
};
use rt::console::Logger;
use rt::events::Emitter;
use rt::{Promise, Result};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// How long orphan destruction stays paused after a corrupt boxes.json was moved aside.
pub const ORPHAN_SWEEP_PAUSE_MS: i64 = 24 * 60 * 60_000;

/// Edits one record in the store's queue. An `Err` (a TS throw) changes nothing and is what the update fails with.
pub type BoxRecordMutation = Box<dyn FnOnce(&mut StoredBox) -> Result<()>>;

/// What the hub (boxes/hub) needs of the box records: read one, and change one in the store's queue (bootstrap token hash,
/// credential hash, `lastSeenAt`, `os`/`arch`/`libc`).
#[async_trait(?Send)]
pub trait BoxRecordStore {
    /// The record as it is now; an update replaces it.
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>>;
    /// The record as written, or `None` when there is no such box.
    async fn update(&self, box_id: &str, mutate: BoxRecordMutation) -> Result<Option<Rc<StoredBox>>>;
}

pub type BoxConnectionSettingsRecord = BoxConnectionSettings;
pub type BlacksmithSettingsRecord = BlacksmithSettings;
pub type BoxProviderSettingsRecord = BoxProviderSettings;

/// What a settings mutation answers: TS returns nothing, or `null` to remove the section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionChange {
    Keep,
    Remove,
}

/// The Tailscale credentials of `box-secrets.json`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TailscaleSecrets {
    pub api_token: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
}

type JsonObject = Map<String, Value>;

/// What [`BoxStore::new`] takes.
#[derive(Clone, Default)]
pub struct BoxStoreOptions {
    pub base_dir: String,
    /// The console when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// For the orphan-sweep pause (`Date.now` when `None`).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// One file's state: the object as read, or why changes are refused.
struct FileState {
    path: String,
    label: &'static str,
    data: RefCell<JsonObject>,
    blocked: RefCell<Option<String>>,
    mode: u32,
}
impl FileState {
    fn new(path: String, label: &'static str, version: i64, records: &str) -> Self {
        let data = Map::from_iter([("version".to_owned(), json!(version)), (records.to_owned(), json!({}))]);
        Self { path, label, data: RefCell::new(data), blocked: RefCell::default(), mode: 0o600 }
    }
}

/// The box records, the plugin's settings and its secrets.
pub struct BoxStore {
    /// `"changed"`, with the box id a write touched, or `None` for settings and secrets.
    pub events: Emitter<Option<String>>,
    /// For the queue.
    me: Weak<Self>,
    boxes: FileState,
    secrets: FileState,
    logger: Rc<dyn Logger>,
    now: Rc<dyn Fn() -> i64>,
    /// The tail of the changes. Never fails.
    queue: RefCell<Promise<()>>,
    /// Parsed records, rebuilt after every load and write.
    records: RefCell<IndexMap<String, Rc<StoredBox>>>,
}

impl BoxStore {
    /// Empty until [`BoxStore::load`].
    pub fn new(options: BoxStoreOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            events: Emitter::new(),
            me: me.clone(),
            boxes: FileState::new(boxes_store_path(&options.base_dir), "boxes.json", BOXES_STORE_VERSION, "boxes"),
            secrets: FileState::new(box_secrets_path(&options.base_dir), "box-secrets.json", BOX_SECRETS_VERSION, "providers"),
            logger: options.logger.unwrap_or_else(rt::console::console),
            now: options.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            queue: RefCell::new(Promise::resolved(())),
            records: RefCell::default(),
        })
    }

    /// Reads both files. Never fails: a file that cannot be used is moved aside or blocks changes (module comment).
    pub async fn load(&self) {
        todo!()
    }

    // Installation

    /// This appdir's installation id, or `None` while no box was created since it was introduced.
    pub fn installation_id(&self) -> Option<String> {
        todo!()
    }

    /// The installation id, made and written now when there is none (before the first new box's record).
    pub async fn ensure_installation_id(&self) -> Result<String> {
        todo!()
    }

    /// Until when (epoch ms) orphan destruction is paused (a corrupt boxes.json was moved aside), or `None`.
    pub fn orphan_sweep_paused_until(&self) -> Option<i64> {
        todo!()
    }

    /// Why changes are refused this run, if they are.
    pub fn blocked_reason(&self) -> Option<String> {
        let boxes = self.boxes.blocked.borrow().clone();
        boxes.or_else(|| self.secrets.blocked.borrow().clone())
    }

    // Records

    /// Every record this build can parse, in file order.
    pub fn list(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().values().cloned().collect()
    }

    /// The record of a box, as it is now; an update replaces it.
    pub fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.records.borrow().get(box_id).cloned()
    }

    /// Every record id in boxes.json, including records this build cannot parse.
    pub fn ids(&self) -> IndexSet<String> {
        todo!()
    }

    /// Add a new record (written before any provider call). Refuses an id that exists.
    pub async fn insert(&self, record: StoredBox) -> Result<Rc<StoredBox>> {
        todo!()
    }

    /// Change one record in the queue: the record as written, or `None` when there is no such box (or this build cannot read it). An
    /// `Err` from `mutate` changes nothing and is the answer.
    pub async fn update(&self, box_id: &str, mutate: impl FnOnce(&mut StoredBox) -> Result<()> + 'static) -> Result<Option<Rc<StoredBox>>> {
        todo!()
    }

    /// Drop records (pruning old destroyed boxes). Records this build cannot parse are never removed.
    pub async fn remove(&self, box_ids: &[String]) -> Result<()> {
        todo!()
    }

    // Settings (boxes.json)

    /// The connection settings; empty when absent or unreadable.
    pub fn connection(&self) -> BoxConnectionSettingsRecord {
        todo!()
    }

    /// The Blacksmith settings; empty when absent or unreadable.
    pub fn blacksmith(&self) -> BlacksmithSettingsRecord {
        todo!()
    }

    /// A provider's settings; empty when absent or unreadable.
    pub fn provider_settings(&self, provider_id: &str) -> BoxProviderSettingsRecord {
        todo!()
    }

    /// Change the connection settings.
    pub async fn update_connection(&self, mutate: impl FnOnce(&mut BoxConnectionSettingsRecord) -> Result<SectionChange> + 'static) -> Result<()> {
        todo!()
    }

    /// Change the Blacksmith settings.
    pub async fn update_blacksmith(&self, mutate: impl FnOnce(&mut BlacksmithSettingsRecord) -> Result<SectionChange> + 'static) -> Result<()> {
        todo!()
    }

    /// Change a provider's settings; [`SectionChange::Remove`] removes its record.
    pub async fn update_provider_settings(
        &self,
        provider_id: &str,
        mutate: impl FnOnce(&mut BoxProviderSettingsRecord) -> Result<SectionChange> + 'static,
    ) -> Result<()> {
        todo!()
    }

    // Secrets (box-secrets.json)

    /// A provider's stored credentials (field id → value), or `None` when there are none.
    pub fn provider_credentials(&self, provider_id: &str) -> Option<IndexMap<String, String>> {
        todo!()
    }

    /// Store (or with `None`, forget) a provider's credentials.
    pub async fn set_provider_credentials(&self, provider_id: &str, credentials: Option<IndexMap<String, String>>) -> Result<()> {
        todo!()
    }

    /// The Tailscale credentials, or `None` without a usable set.
    pub fn tailscale(&self) -> Option<TailscaleSecrets> {
        todo!()
    }

    /// Store (or with `None`, forget) the Tailscale credentials.
    pub async fn set_tailscale(&self, secrets: Option<TailscaleSecrets>) -> Result<()> {
        todo!()
    }

    /// The administrator password the provider returned for a Windows box.
    pub fn windows_password(&self, box_id: &str) -> Option<String> {
        todo!()
    }

    /// Store (or with `None`, forget) a Windows box's password.
    pub async fn set_windows_password(&self, box_id: &str, password: Option<&str>) -> Result<()> {
        todo!()
    }

    /// Every write queued so far has landed (or failed).
    pub async fn flush(&self) {
        let queue = self.queue.borrow().clone();
        queue.await
    }
}

#[async_trait(?Send)]
impl BoxRecordStore for BoxStore {
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        BoxStore::get(self, box_id)
    }
    async fn update(&self, box_id: &str, mutate: BoxRecordMutation) -> Result<Option<Rc<StoredBox>>> {
        BoxStore::update(self, box_id, mutate).await
    }
}
