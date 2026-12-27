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
use super::errors::{BoxError, BoxServiceErrorCode::BoxesUnavailable};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxErrorCode;
use orq_config_3::config_pkg::{
    BLACKSMITH_SETTINGS_SCHEMA, BOX_CONNECTION_SETTINGS_SCHEMA, BOX_INSTALLATION_ID_PATTERN, BOX_PROVIDER_SETTINGS_SCHEMA, BOX_SECRETS_VERSION,
    BOXES_STORE_VERSION, BlacksmithSettings, BoxConnectionSettings, BoxProviderSettings, STORED_BOX_SCHEMA, StoredBox, box_secrets_path, boxes_store_path,
};
use rt::console::Logger;
use rt::events::Emitter;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::dirname;
use rt::{Error, Promise, Result, crypto, date, json, re};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use zod::Schema;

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

/// A map field of `parent`, created when missing or not an object (the bad value is only replaced on write).
fn object_field<'p>(parent: &'p mut JsonObject, key: &str) -> &'p mut JsonObject {
    let value = parent.entry(key).or_insert_with(|| Map::new().into());
    if !value.is_object() {
        *value = Map::new().into();
    }
    match value {
        Value::Object(map) => map,
        _ => unreachable!("made an object above"),
    }
}

/// The value as a `T`, `None` when it is absent or does not parse.
fn section<T: DeserializeOwned>(value: Option<&Value>, schema: &Schema) -> Option<T> {
    schema.safe_parse_as(value?).ok()
}

/// An error's code, for a log line that must not quote it.
fn code_of(error: &Error) -> &str {
    error.code().unwrap_or("unknown error")
}

/// Write `content` to `path` via a temp file and rename, fsyncing the file before and its directory after the rename. Writes through
/// a symlinked path to its target; the mode is always `mode`.
async fn write_file_durable(path: &str, content: &str, mode: u32) -> Result<()> {
    // ENOENT (a new file, or a broken link): write at the given path.
    let target = fs::realpath(path).await.unwrap_or_else(|_| path.to_owned());
    let dir = dirname(&target);
    fs::mkdir(&dir, MkdirOptions::RECURSIVE).await?;
    let tmp = format!("{target}.{}.tmp", crypto::random_uuid());
    let written = async {
        let handle = fs::open_with_mode(&tmp, "w", i64::from(mode)).await?;
        let filled: Result<()> = async {
            handle.write_file(content).await?;
            handle.chmod(i64::from(mode)).await?;
            handle.sync().await
        }
        .await;
        // As in a `finally`: a failing close hides the write's own error.
        handle.close().await?;
        filled?;
        fs::rename(&tmp, &target).await
    };
    if let Err(error) = written.await {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
        return Err(error);
    }
    // The rename is durable once the directory entry is; platforms that cannot open or sync a directory (Windows) have nothing more
    // to do.
    let Ok(handle) = fs::open(&dir, "r").await else { return Ok(()) };
    let _ = handle.sync().await;
    handle.close().await
}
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreFile {
    Boxes,
    Secrets,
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
        let moved_aside = self
            .load_file(&self.boxes, |data| data.is_object() && data.get("boxes").is_none_or(Value::is_object))
            .await;
        self.load_file(&self.secrets, Value::is_object).await;
        self.reindex();
        if let Some(moved_aside) = moved_aside {
            self.pause_orphan_sweep(&moved_aside).await;
        }
        self.events.emit(&None);
    }

    // Installation

    /// This appdir's installation id, or `None` while no box was created since it was introduced.
    pub fn installation_id(&self) -> Option<String> {
        installation_id_of(&self.boxes.data.borrow())
    }

    /// The installation id, made and written now when there is none (before the first new box's record).
    pub async fn ensure_installation_id(&self) -> Result<String> {
        if let Some(existing) = self.installation_id() {
            return Ok(existing);
        }
        self.change(StoreFile::Boxes, |data| {
            if installation_id_of(data).is_some() {
                return Ok(false);
            }
            data.insert("installationId".into(), json!(crypto::random_hex(4)));
            Ok(true)
        })
        .await?;
        self.installation_id().ok_or_else(|| Error::new("the installation id was not kept"))
    }

    /// Until when (epoch ms) orphan destruction is paused (a corrupt boxes.json was moved aside), or `None`.
    pub fn orphan_sweep_paused_until(&self) -> Option<i64> {
        let at = self.boxes.data.borrow().get("orphanSweepPausedUntil").and_then(Value::as_str).and_then(date::parse_ms);
        at.filter(|at| *at > (self.now)())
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
        self.boxes.data.borrow().get("boxes").and_then(Value::as_object).map_or_else(IndexSet::new, |boxes| boxes.keys().cloned().collect())
    }

    /// Add a new record (written before any provider call). Refuses an id that exists.
    pub async fn insert(&self, record: StoredBox) -> Result<Rc<StoredBox>> {
        let parsed = STORED_BOX_SCHEMA.parse(&json::to_value(&record))?;
        let id = record.id;
        let key = id.clone();
        self.change(StoreFile::Boxes, move |data| {
            let boxes = object_field(data, "boxes");
            if boxes.contains_key(&key) {
                return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, format!("Box {key} already exists.")).into());
            }
            boxes.insert(key, parsed);
            Ok(true)
        })
        .await?;
        self.events.emit(&Some(id.clone()));
        self.get(&id).ok_or_else(|| Error::new(format!("Box {id} was not kept")))
    }

    /// Change one record in the queue: the record as written, or `None` when there is no such box (or this build cannot read it). An
    /// `Err` from `mutate` changes nothing and is the answer.
    pub async fn update(&self, box_id: &str, mutate: impl FnOnce(&mut StoredBox) -> Result<()> + 'static) -> Result<Option<Rc<StoredBox>>> {
        let found = Rc::new(Cell::new(false));
        let (id, seen) = (box_id.to_owned(), found.clone());
        self.change(StoreFile::Boxes, move |data| {
            let boxes = object_field(data, "boxes");
            // A record this build cannot read is never rewritten through it.
            let Some(Ok(mut record)) = boxes.get(&id).map(|raw| STORED_BOX_SCHEMA.safe_parse_as::<StoredBox>(raw)) else { return Ok(false) };
            mutate(&mut record)?;
            boxes.insert(id, STORED_BOX_SCHEMA.parse(&json::to_value(&record))?);
            seen.set(true);
            Ok(true)
        })
        .await?;
        if !found.get() {
            return Ok(None);
        }
        self.events.emit(&Some(box_id.to_owned()));
        Ok(self.get(box_id))
    }

    /// Drop records (pruning old destroyed boxes). Records this build cannot parse are never removed.
    pub async fn remove(&self, box_ids: &[String]) -> Result<()> {
        if box_ids.is_empty() {
            return Ok(());
        }
        let ids = box_ids.to_vec();
        self.change(StoreFile::Boxes, move |data| {
            let boxes = object_field(data, "boxes");
            let mut changed = false;
            for id in &ids {
                if boxes.get(id).is_some_and(|raw| STORED_BOX_SCHEMA.safe_parse(raw).is_ok()) {
                    json::delete(boxes, id);
                    changed = true;
                }
            }
            Ok(changed)
        })
        .await?;
        for id in box_ids {
            self.events.emit(&Some(id.clone()));
        }
        Ok(())
    }

    // Settings (boxes.json)

    /// The connection settings; empty when absent or unreadable.
    pub fn connection(&self) -> BoxConnectionSettingsRecord {
        section(self.boxes.data.borrow().get("connection"), &BOX_CONNECTION_SETTINGS_SCHEMA).unwrap_or_default()
    }

    /// The Blacksmith settings; empty when absent or unreadable.
    pub fn blacksmith(&self) -> BlacksmithSettingsRecord {
        section(self.boxes.data.borrow().get("blacksmith"), &BLACKSMITH_SETTINGS_SCHEMA).unwrap_or_default()
    }

    /// A provider's settings; empty when absent or unreadable.
    pub fn provider_settings(&self, provider_id: &str) -> BoxProviderSettingsRecord {
        let data = self.boxes.data.borrow();
        section(data.get("providers").and_then(|providers| providers.get(provider_id)), &BOX_PROVIDER_SETTINGS_SCHEMA).unwrap_or_default()
    }

    /// Change the connection settings.
    pub async fn update_connection(&self, mutate: impl FnOnce(&mut BoxConnectionSettingsRecord) -> Result<SectionChange> + 'static) -> Result<()> {
        self.change_section(None, "connection", &BOX_CONNECTION_SETTINGS_SCHEMA, mutate).await
    }

    /// Change the Blacksmith settings.
    pub async fn update_blacksmith(&self, mutate: impl FnOnce(&mut BlacksmithSettingsRecord) -> Result<SectionChange> + 'static) -> Result<()> {
        self.change_section(None, "blacksmith", &BLACKSMITH_SETTINGS_SCHEMA, mutate).await
    }

    /// Change a provider's settings; [`SectionChange::Remove`] removes its record.
    pub async fn update_provider_settings(
        &self,
        provider_id: &str,
        mutate: impl FnOnce(&mut BoxProviderSettingsRecord) -> Result<SectionChange> + 'static,
    ) -> Result<()> {
        self.change_section(Some("providers"), provider_id, &BOX_PROVIDER_SETTINGS_SCHEMA, mutate).await
    }

    // Secrets (box-secrets.json)

    /// A provider's stored credentials (field id → value), or `None` when there are none.
    pub fn provider_credentials(&self, provider_id: &str) -> Option<IndexMap<String, String>> {
        let data = self.secrets.data.borrow();
        let stored = data.get("providers")?.get(provider_id)?.as_object()?;
        let credentials: Option<IndexMap<_, _>> = stored.iter().map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect();
        credentials.filter(|credentials| !credentials.is_empty())
    }

    /// Store (or with `None`, forget) a provider's credentials.
    pub async fn set_provider_credentials(&self, provider_id: &str, credentials: Option<IndexMap<String, String>>) -> Result<()> {
        let id = provider_id.to_owned();
        self.change(StoreFile::Secrets, move |data| {
            let providers = object_field(data, "providers");
            match credentials {
                None => return Ok(json::delete(providers, &id).is_some()),
                Some(credentials) => providers.insert(id, json::to_value(&credentials)),
            };
            Ok(true)
        })
        .await?;
        self.events.emit(&None);
        Ok(())
    }

    /// The Tailscale credentials, or `None` without a usable set.
    pub fn tailscale(&self) -> Option<TailscaleSecrets> {
        let data = self.secrets.data.borrow();
        let stored = data.get("tailscale")?.as_object()?;
        // One that is there but no text makes the set unreadable; an empty one is a missing one.
        let secret = |key: &str| match stored.get(key) {
            None => Some(None),
            Some(value) => value.as_str().map(|value| Some(value.to_owned()).filter(|value| !value.is_empty())),
        };
        let secrets = TailscaleSecrets {
            api_token: secret("apiToken")?,
            oauth_client_id: secret("oauthClientId")?,
            oauth_client_secret: secret("oauthClientSecret")?,
        };
        let usable = secrets.api_token.is_some() || (secrets.oauth_client_id.is_some() && secrets.oauth_client_secret.is_some());
        usable.then_some(secrets)
    }

    /// Store (or with `None`, forget) the Tailscale credentials.
    pub async fn set_tailscale(&self, secrets: Option<TailscaleSecrets>) -> Result<()> {
        self.change(StoreFile::Secrets, move |data| {
            let Some(secrets) = secrets else { return Ok(json::delete(data, "tailscale").is_some()) };
            let fields = [("apiToken", secrets.api_token), ("oauthClientId", secrets.oauth_client_id), ("oauthClientSecret", secrets.oauth_client_secret)];
            let stored: Map<_, _> = fields.into_iter().filter_map(|(key, value)| Some((key.to_owned(), json!(value?)))).collect();
            data.insert("tailscale".into(), stored.into());
            Ok(true)
        })
        .await?;
        self.events.emit(&None);
        Ok(())
    }

    /// The administrator password the provider returned for a Windows box.
    pub fn windows_password(&self, box_id: &str) -> Option<String> {
        self.secrets.data.borrow().get("windowsPasswords")?.as_object()?.get(box_id)?.as_str().map(str::to_owned)
    }

    /// Store (or with `None`, forget) a Windows box's password.
    pub async fn set_windows_password(&self, box_id: &str, password: Option<&str>) -> Result<()> {
        let (id, password) = (box_id.to_owned(), password.map(str::to_owned));
        self.change(StoreFile::Secrets, move |data| {
            let passwords = object_field(data, "windowsPasswords");
            match password {
                None => return Ok(json::delete(passwords, &id).is_some()),
                Some(password) => passwords.insert(id, json!(password)),
            };
            Ok(true)
        })
        .await
    }

    /// Every write queued so far has landed (or failed).
    pub async fn flush(&self) {
        let queue = self.queue.borrow().clone();
        queue.await
    }

    // Internals

    /// `parent`: the map of the file's data the section is in, the data itself when `None`.
    async fn change_section<T: Serialize + DeserializeOwned>(
        &self,
        parent: Option<&'static str>,
        key: &str,
        schema: &'static Schema,
        mutate: impl FnOnce(&mut T) -> Result<SectionChange> + 'static,
    ) -> Result<()> {
        let key = key.to_owned();
        self.change(StoreFile::Boxes, move |data| {
            let parent = match parent {
                Some(name) => object_field(data, name),
                None => data,
            };
            let empty = json!({});
            // A section this build cannot read is never written over.
            let Ok(mut value) = schema.safe_parse_as::<T>(parent.get(&key).unwrap_or(&empty)) else {
                let message = format!("boxes.json has a malformed \"{key}\" section; refusing to overwrite it.");
                return Err(BoxError::new(500, BoxesUnavailable, message).into());
            };
            match mutate(&mut value)? {
                SectionChange::Remove => {
                    json::delete(parent, &key);
                }
                SectionChange::Keep => {
                    let value = schema.parse(&json::to_value(&value))?;
                    parent.insert(key, value);
                }
            }
            Ok(true)
        })
        .await?;
        self.events.emit(&None);
        Ok(())
    }

    fn file(&self, file: StoreFile) -> &FileState {
        match file {
            StoreFile::Boxes => &self.boxes,
            StoreFile::Secrets => &self.secrets,
        }
    }

    /// Run `mutate` against a copy of `file`'s data in the queue; write it when `mutate` did not answer `false`, then make it the
    /// state. An `Err` from `mutate` or the write changes nothing.
    fn change(&self, which: StoreFile, mutate: impl FnOnce(&mut JsonObject) -> Result<bool> + 'static) -> Promise<Result<()>> {
        let Some(me) = self.me.upgrade() else { return Promise::resolved(Err(Error::new("the box store is gone"))) };
        let previous = self.queue.borrow().clone();
        let run = rt::spawn(async move {
            previous.await;
            let file = me.file(which);
            if let Some(reason) = &*file.blocked.borrow() {
                let message = format!("{} is read-only: {reason}. Nothing is saved until it is fixed and the daemon restarts.", file.label);
                return Err(BoxError::new(503, BoxesUnavailable, message).into());
            }
            let mut next = file.data.borrow().clone();
            if !mutate(&mut next)? {
                return Ok(());
            }
            me.write(file, &next).await?;
            *file.data.borrow_mut() = next;
            if which == StoreFile::Boxes {
                me.reindex();
            }
            Ok(())
        });
        let landed = run.clone();
        *self.queue.borrow_mut() = rt::spawn(async move {
            let _ = landed.await;
        });
        run
    }

    async fn write(&self, file: &FileState, data: &JsonObject) -> Result<()> {
        let Err(error) = write_file_durable(&file.path, &format!("{}\n", json::stringify_pretty(data, 2)), file.mode).await else { return Ok(()) };
        let code = code_of(&error);
        self.logger.error(&format!("Failed to write {} ({code})", file.label));
        Err(BoxError::new(500, BoxesUnavailable, format!("Could not save {} ({code}).", file.label)).into())
    }

    /// Resolves the text of a corrupt file it moved aside, else `None`.
    async fn load_file(&self, file: &FileState, valid: impl Fn(&Value) -> bool) -> Option<String> {
        let text = match fs::read_file_to_string(&file.path).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.block(file, format!("it could not be read ({})", code_of(&error)));
                }
                return None;
            }
        };
        let detail = match json::parse(&text) {
            Ok(Value::Object(data)) => {
                let data = Value::Object(data);
                if valid(&data)
                    && let Value::Object(data) = data
                {
                    *file.data.borrow_mut() = data;
                    return None;
                }
                "not a valid store"
            }
            Ok(_) => "not a valid store",
            Err(_) => "not JSON",
        };
        let aside = format!("{}.corrupt-{}", file.path, re!("[:.]", "g").replace(&date::now_iso(), "-"));
        if let Err(move_error) = fs::rename(&file.path, &aside).await {
            self.block(file, format!("it is unreadable ({detail}) and could not be moved aside ({})", code_of(&move_error)));
            return None;
        }
        self.logger.warn(&format!("{} is unreadable ({detail}); moved it to {aside} and started empty.", file.label));
        Some(text)
    }

    /// boxes.json was moved aside: keep its installation id when the text still shows it (a truncated file usually does), and pause
    /// orphan destruction, written to the fresh file.
    async fn pause_orphan_sweep(&self, moved_text: &str) {
        let salvaged = re!(r#""installationId"\s*:\s*"([0-9a-f]{8})""#).exec(moved_text).map(|found| found.str(1).to_owned());
        let until = date::iso((self.now)() + ORPHAN_SWEEP_PAUSE_MS);
        let paused_until = until.clone();
        let pause = move |data: &mut JsonObject| {
            if let Some(salvaged) = &salvaged {
                data.insert("installationId".into(), json!(salvaged));
            }
            data.insert("orphanSweepPausedUntil".into(), json!(paused_until));
        };
        let write = pause.clone();
        let written = self.change(StoreFile::Boxes, move |data| {
            write(data);
            Ok(true)
        });
        if written.await.is_err() {
            // Logged by `write`; the pause then holds for this run only.
            pause(&mut self.boxes.data.borrow_mut());
        }
        self.logger.warn(&format!(
            "boxes.json was moved aside: Orquester destroys no unrecorded box of this installation until {until}. Check the moved file and the providers' consoles for boxes that are still wanted."
        ));
    }

    fn block(&self, file: &FileState, reason: String) {
        self.logger.error(&format!("{}: {reason}. Box changes are refused until it is fixed and the daemon restarts.", file.label));
        *file.blocked.borrow_mut() = Some(reason);
    }

    fn reindex(&self) {
        let mut records = IndexMap::new();
        for (id, raw) in self.boxes.data.borrow().get("boxes").and_then(Value::as_object).into_iter().flatten() {
            if let Ok(record) = STORED_BOX_SCHEMA.safe_parse_as::<StoredBox>(raw)
                && record.id == *id
            {
                records.insert(id.clone(), Rc::new(record));
            }
        }
        *self.records.borrow_mut() = records;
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

/// The installation id of `boxes.json`, when it has the shape of one.
fn installation_id_of(data: &JsonObject) -> Option<String> {
    data.get("installationId").and_then(Value::as_str).filter(|id| BOX_INSTALLATION_ID_PATTERN.test(id)).map(str::to_owned)
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
