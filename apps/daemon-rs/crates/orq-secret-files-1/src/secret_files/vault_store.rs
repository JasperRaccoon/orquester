//! Port of apps/daemon/src/secret-files/vault-store.ts
//!
//! The secret-files vault store: `<appdir>/daemon/secret-files/` (dir 0700) holding `vaults.json` (0600, a tolerant
//! schema in `orq-config-1`) and content blobs (0600) keyed by content sha256.
//!
//! Host-only. Nothing here is ever sent to a client as-is: the service maps records to the wire types of `@orquester/api`, which
//! carry opaque version ids, never content or content hashes. Nothing here logs content or content hashes either.
//!
//! Durability:
//! - every load and update runs on ONE serialized chain for the whole store;
//! - a blob is written atomically (temp file, fsync, rename) BEFORE the index that points at it, and the in-memory index changes
//!   only after the index write landed — a failed write leaves memory and disk on the old record;
//! - after each successful write (and at load) blobs no record references are deleted, best effort (a retired file's kept history
//!   is a reference too) — but never while a moved-aside `vaults.json.corrupt-*` exists (restoring it by hand needs its blobs),
//!   and never a blob whose sha256 appears in a record this build could not read;
//! - a corrupt index is moved aside and the store starts empty; an unreadable one (permissions, EIO, …) makes the store read-only
//!   for this run.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{SECRET_FILE_HISTORY_MAX, SECRET_FILE_MAX_BYTES, SecretFileUpdatedBy, SecretFileUpdatedByKind, repo_key_problem};
use orq_config_3::config_pkg::{
    SECRET_BLOBS_DIR_NAME, SECRET_VAULT_INDEX_FILE, SECRET_VAULT_RECORD_SCHEMA, SecretVaultCloneRecordConfig, SecretVaultFileRecordConfig,
    SecretVaultFileVersionRecord, SecretVaultRecordConfig, SecretVaultUpdatedByKind, SecretVaultUpdatedByRecord, SecretVaultsFile,
    is_secret_blob_sha256, is_valid_name, parse_secret_vaults_config, secret_vault_key, serialize_secret_vaults_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{Logger, console};
use rt::date::Date;
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::{Error, ErrorClass, LocalBoxFuture, Promise, base64, crypto, path, promise, re, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// One stored version of one file. `id` is opaque and random, what the wire calls `version`; `sha256` (hex, of the content) is
/// host-only, never sent. Like every record here, the persisted type itself: unknown keys ride in `extra`.
pub type VaultFileVersion = SecretVaultFileVersionRecord;

/// One managed (or retired) file: `path` relative to the clone root, `/`-separated; `versions` newest first (`versions[0]` is
/// current), at most `SECRET_FILE_HISTORY_MAX`.
pub type VaultFileRecord = SecretVaultFileRecordConfig;

/// Per clone, per managed path: the vault version id that clone last received or pushed (`baselines`), and since when the clone is
/// no longer listed with the repo (`unlisted_at`; absent: listed); see the service's pruning grace.
pub type VaultCloneRecord = SecretVaultCloneRecordConfig;

/// One vault. `retired`: files no longer managed (unmanaged or excluded), their history kept for manual recovery: these versions
/// count as blob references and are capped like a managed file's. `excluded`: candidate paths the user turned off. `clones`: keyed by
/// project directory (as `ProjectSummary.path`).
pub type VaultRecord = SecretVaultRecordConfig;

/// Inside an `update`: store content first, get its new version (deduplicated by sha256).
#[async_trait(?Send)]
pub trait VaultTransaction {
    async fn put_content(&self, content: &[u8], updated_by: &SecretFileUpdatedBy) -> rt::Result<VaultFileVersion>;
}

/// The `mutate` of [`SecretVaultStore::update`]: a deep copy of the current record (`None`: none yet) → the next one (`None`: delete
/// it). `Box::new(|current, tx| Box::pin(async move { … }))`; it owns what it captures, because the store runs it on its own chain.
pub type VaultMutate = Box<dyn FnOnce(Option<VaultRecord>, Rc<dyn VaultTransaction>) -> LocalBoxFuture<'static, rt::Result<Option<VaultRecord>>>>;

rt::string_enum! {
    /// `SecretVaultStoreError["code"]`.
    pub enum SecretVaultStoreErrorCode {
        SecretFilesUnavailable = "SECRET_FILES_UNAVAILABLE",
        SecretFilesError = "SECRET_FILES_ERROR",
    }
}

/// What every operation of the store fails with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretVaultStoreError {
    pub code: SecretVaultStoreErrorCode,
    pub message: String,
}
impl SecretVaultStoreError {
    pub fn new(code: SecretVaultStoreErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for SecretVaultStoreError {
    fn name(&self) -> Cow<'static, str> {
        "SecretVaultStoreError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The constructor argument of [`SecretVaultStore`].
#[derive(Clone, Default)]
pub struct SecretVaultStoreOptions {
    /// `<appdir>/daemon/secret-files` (a `config_pkg` path helper).
    pub dir: String,
    /// `new Date()` when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// How a moved-aside `vaults.json` starts.
fn moved_aside_prefix() -> String {
    format!("{SECRET_VAULT_INDEX_FILE}.corrupt-")
}

/// The [`VaultTransaction`] of one update.
struct Transaction {
    store: Rc<SecretVaultStore>,
    open: Cell<bool>,
    /// The sha256 of everything stored in this update.
    stored: RefCell<HashSet<String>>,
}
#[async_trait(?Send)]
impl VaultTransaction for Transaction {
    async fn put_content(&self, content: &[u8], updated_by: &SecretFileUpdatedBy) -> rt::Result<VaultFileVersion> {
        if !self.open.get() {
            return Err(failed("The vault update is already over."));
        }
        if content.len() > SECRET_FILE_MAX_BYTES {
            return Err(failed("The file is too large for the vault."));
        }
        let sha256 = crypto::sha256_hex(content);
        self.store.store_blob(&sha256, content).await?;
        self.stored.borrow_mut().insert(sha256.clone());
        Ok(VaultFileVersion {
            id: new_version_id(),
            sha256,
            updated_at: (self.store.now)().to_iso_string()?,
            updated_by: copy_updated_by(updated_by),
            extra: Map::new(),
        })
    }
}

/// The vault store: `load` once at boot, then every read is from memory and every write goes through `update`.
pub struct SecretVaultStore {
    dir: String,
    index_file: String,
    blobs_dir: String,
    now: Rc<dyn Fn() -> Date>,
    logger: Rc<dyn Logger>,
    /// By `secret_vault_key`. Never mutated in place: an update swaps in a new map once its write landed.
    records: RefCell<Rc<IndexMap<String, VaultRecord>>>,
    /// `vaults` entries this build cannot read, written back verbatim.
    rejected: RefCell<Vec<Value>>,
    /// Unknown top-level keys, written back verbatim.
    extra: RefCell<Map<String, Value>>,
    /// `None`: writable.
    blocked_reason: RefCell<Option<String>>,
    /// The tail of the one write chain.
    chain: RefCell<Promise<()>>,
}

impl SecretVaultStore {
    /// Not loaded yet: read-only until [`Self::load`].
    pub fn new(options: SecretVaultStoreOptions) -> Rc<Self> {
        let SecretVaultStoreOptions { dir, now, logger } = options;
        Rc::new(Self {
            index_file: path::join(&[&dir, SECRET_VAULT_INDEX_FILE]),
            blobs_dir: path::join(&[&dir, SECRET_BLOBS_DIR_NAME]),
            dir,
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            logger: logger.unwrap_or_else(console),
            records: RefCell::default(),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            blocked_reason: RefCell::new(Some("the vault store is not loaded".into())),
            chain: RefCell::new(Promise::resolved(())),
        })
    }

    /// Read (or create) the store; a corrupt index is moved aside, an unreadable one makes the store read-only. Queued now, behind
    /// the operations already on the chain; it never fails.
    pub fn load(self: &Rc<Self>) -> Promise<()> {
        let store = self.clone();
        self.enqueue(async move { store.load_now().await })
    }

    /// False before load and after an unreadable index: every `update` fails with SECRET_FILES_UNAVAILABLE.
    pub fn writable(&self) -> bool {
        self.blocked_reason.borrow().is_none()
    }

    /// Copies of every vault, in file order.
    pub fn list(&self) -> Vec<VaultRecord> {
        self.records.borrow().values().cloned().collect()
    }

    /// A copy of one vault.
    pub fn get(&self, workspace: &str, repo_key: &str) -> Option<VaultRecord> {
        self.records.borrow().get(&secret_vault_key(workspace, repo_key)).cloned()
    }

    /// Serialized read-modify-write of one vault. Queued now: updates run one at a time, in call order, across the whole store.
    /// Content stored through the transaction is durable before the index points at it; versions beyond `SECRET_FILE_HISTORY_MAX`
    /// are dropped and their blobs swept when unreferenced.
    ///
    /// The store owns the record's `workspace`/`repo_key` (a change is refused), `created_at` (kept from the current record) and
    /// `updated_at` (stamped when anything else changed; a no-op result writes nothing). Unknown fields on the copy `mutate` gets are
    /// written back if `mutate` keeps them. A result the index schema would not read back fails with SECRET_FILES_ERROR; an error of
    /// `mutate` is passed on as it is.
    pub fn update(self: &Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> Promise<rt::Result<Option<VaultRecord>>> {
        let (store, workspace, repo_key) = (self.clone(), workspace.to_string(), repo_key.to_string());
        self.enqueue(async move { store.update_now(&workspace, &repo_key, mutate).await })
    }

    /// The content of a version (by its sha256). SECRET_FILES_ERROR when the blob is gone or damaged.
    pub async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        if !is_secret_blob_sha256(sha256) {
            return Err(failed("Not a stored content id."));
        }
        let bytes = fs::read_file(&path::join(&[&self.blobs_dir, sha256]))
            .await
            .map_err(|error| failed(format!("The stored content could not be read ({}).", error_code(&error))))?;
        if crypto::sha256_hex(&bytes) != sha256 {
            return Err(failed("The stored content is damaged."));
        }
        Ok(bytes)
    }

    /// `task` starts once everything queued before it is over, and never on the caller's stack.
    fn enqueue<T: Clone + 'static>(&self, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let before = self.chain.borrow().clone();
        let result = promise::spawn(async move {
            promise::tick().await;
            before.await;
            task.await
        });
        let done = result.clone();
        *self.chain.borrow_mut() = promise::spawn(async move {
            done.await;
        });
        result
    }

    async fn load_now(&self) {
        *self.records.borrow_mut() = Rc::default();
        self.rejected.borrow_mut().clear();
        self.extra.borrow_mut().clear();
        *self.blocked_reason.borrow_mut() = None;
        if let Err(error) = self.make_dirs().await {
            self.block(format!("the secret files directory could not be created ({})", error_code(&error)));
            return;
        }
        // An existing directory keeps whatever mode it had: tighten it.
        for path in [&self.dir, &self.blobs_dir] {
            if let Err(error) = fs::chmod(path, 0o700).await {
                self.logger.warn(&format!("Could not restrict {path} to 0700 ({}).", error_code(&error)));
            }
        }
        let text = match fs::read_file_to_string(&self.index_file).await {
            Ok(text) => text,
            Err(error) if error_code(&error) == "ENOENT" => return self.sweep_blobs(true).await,
            Err(error) => {
                self.block(format!("{SECRET_VAULT_INDEX_FILE} could not be read ({})", error_code(&error)));
                return;
            }
        };
        let parsed = match json::parse(&text).and_then(|raw| parse_secret_vaults_config(&raw)) {
            Ok(parsed) => parsed,
            Err(error) => {
                // A JSON syntax error's message can quote the file; say only what kind of failure it was.
                self.quarantine(if error.name() == "SyntaxError" { "not valid JSON" } else { error.message() }).await;
                return;
            }
        };
        let records = parsed.vaults.into_iter().map(|record| (secret_vault_key(&record.workspace, &record.repo_key), record));
        *self.records.borrow_mut() = Rc::new(records.collect());
        let rejected = parsed.rejected.len();
        *self.rejected.borrow_mut() = parsed.rejected;
        *self.extra.borrow_mut() = parsed.extra;
        if rejected > 0 {
            self.logger.warn(&format!(
                "{SECRET_VAULT_INDEX_FILE}: {rejected} vault(s) this build cannot read (malformed, a newer shape, \
                 or a repeated workspace and repo) are not listed; they stay in the file untouched, and so does their content."
            ));
        }
        self.sweep_blobs(true).await;
    }

    async fn make_dirs(&self) -> rt::Result<()> {
        fs::mkdir(&path::dirname(&self.dir), MkdirOptions::RECURSIVE).await?;
        fs::mkdir(&self.dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        fs::mkdir(&self.blobs_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        Ok(())
    }

    async fn update_now(self: &Rc<Self>, workspace: &str, repo_key: &str, mutate: VaultMutate) -> rt::Result<Option<VaultRecord>> {
        if let Some(reason) = &*self.blocked_reason.borrow() {
            return Err(SecretVaultStoreError::new(
                SecretVaultStoreErrorCode::SecretFilesUnavailable,
                format!("Secret files are read-only: {reason}. Nothing is saved until it is fixed and the daemon restarts."),
            )
            .into());
        }
        if !is_valid_name(workspace) || repo_key_problem(repo_key).is_some() {
            return Err(failed("Not a vault's workspace and repo."));
        }
        let key = secret_vault_key(workspace, repo_key);
        let current = self.records.borrow().get(&key).cloned();
        let tx = Rc::new(Transaction { store: self.clone(), open: Cell::new(true), stored: RefCell::default() });
        let next = mutate(current.clone(), tx.clone()).await;
        tx.open.set(false);

        let Some(next) = next? else {
            if current.is_none() {
                return Ok(None);
            }
            let mut records = self.records.borrow().as_ref().clone();
            records.shift_remove(&key);
            self.replace_records(records).await?;
            return Ok(None);
        };

        let record = self.normalize(next, workspace, repo_key, current.as_ref())?;
        if let Some(current) = &current
            && same_but_updated_at(current, &record)
        {
            return Ok(Some(current.clone()));
        }
        let stored = tx.stored.borrow().clone();
        self.require_blobs(&record, current.as_ref(), stored).await?;
        let mut records = self.records.borrow().as_ref().clone();
        records.insert(key, record.clone());
        self.replace_records(records).await?;
        Ok(Some(record))
    }

    /// The index first, memory once it landed, then the blobs nothing references any more.
    async fn replace_records(&self, records: IndexMap<String, VaultRecord>) -> rt::Result<()> {
        self.write_index(&records).await?;
        *self.records.borrow_mut() = Rc::new(records);
        self.sweep_blobs(false).await;
        Ok(())
    }

    /// The record as stored: history trimmed, timestamps stamped, checked against the index schema.
    fn normalize(&self, mut next: VaultRecord, workspace: &str, repo_key: &str, current: Option<&VaultRecord>) -> rt::Result<VaultRecord> {
        if next.workspace != workspace || next.repo_key != repo_key {
            return Err(failed("A vault update may not change the vault's workspace or repo."));
        }
        let stamp = (self.now)().to_iso_string()?;
        for file in next.files.iter_mut().chain(next.retired.iter_mut().flatten()) {
            // The newest are kept.
            file.versions.truncate(SECRET_FILE_HISTORY_MAX);
        }
        next.created_at = current.map_or_else(|| stamp.clone(), |current| current.created_at.clone());
        next.updated_at = stamp;
        SECRET_VAULT_RECORD_SCHEMA.safe_parse_as(&json::to_value(&next)).map_err(|error| {
            let issue = error.first();
            let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(|| "the record".into(), |issue| issue.path_join("."));
            failed(format!("The vault record is invalid ({place}: {}).", issue.map_or("invalid", |issue| &issue.message)))
        })
    }

    /// Every version the record adds must point at content on disk: `known`, stored in this update, or already referenced by
    /// the current record (whose blobs were durable before it was written).
    async fn require_blobs(&self, record: &VaultRecord, current: Option<&VaultRecord>, mut known: HashSet<String>) -> rt::Result<()> {
        known.extend(current.into_iter().flat_map(referenced_blobs).map(Into::into));
        for sha256 in referenced_blobs(record) {
            if known.contains(sha256) {
                continue;
            }
            if !fs::stat(&path::join(&[&self.blobs_dir, sha256])).await.is_ok_and(|stats| stats.is_file()) {
                return Err(failed("A version points at content the vault does not have."));
            }
            known.insert(sha256.into());
        }
        Ok(())
    }

    /// The whole index (0600), atomically. SECRET_FILES_ERROR when it did not land.
    async fn write_index(&self, records: &IndexMap<String, VaultRecord>) -> rt::Result<()> {
        let data = serialize_secret_vaults_file(&SecretVaultsFile {
            version: 1,
            vaults: records.values().cloned().collect(),
            rejected: self.rejected.borrow().clone(),
            extra: self.extra.borrow().clone(),
        });
        let text = format!("{}\n", json::stringify_pretty(&data, 2));
        write_file_atomic(&self.index_file, &text, 0o600, false, WriteFileAtomicOptions::default()).await.map_err(|error| {
            self.logger.error(&format!("Could not write the secret files vault index ({}).", error_code(&error)));
            failed(format!("The vault could not be saved ({}).", error_code(&error)))
        })
    }

    /// `blobs/<sha256>` (0600), atomically and synced; an intact existing blob is reused.
    async fn store_blob(&self, sha256: &str, content: &[u8]) -> rt::Result<()> {
        let target = path::join(&[&self.blobs_dir, sha256]);
        // Missing (or unreadable): write it.
        if let Ok(bytes) = fs::read_file(&target).await {
            if crypto::sha256_hex(&bytes) == sha256 {
                let _ = fs::chmod(&target, 0o600).await;
                return Ok(());
            }
            self.logger.warn("A stored secret file blob was damaged; writing it again.");
        }
        let temp = path::join(&[&self.blobs_dir, &format!(".{sha256}.{}.tmp", crypto::random_uuid())]);
        if let Err(error) = self.write_blob(&temp, &target, content).await {
            let _ = fs::unlink(&temp).await;
            return Err(failed(format!("The content could not be stored ({}).", error_code(&error))));
        }
        // The rename itself durable before the index can name the blob (best effort: not every filesystem syncs a directory).
        if let Ok(dir) = fs::open(&self.blobs_dir, "r").await {
            let _ = dir.sync().await;
            let _ = dir.close().await;
        }
        Ok(())
    }

    async fn write_blob(&self, temp: &str, target: &str, content: &[u8]) -> rt::Result<()> {
        fs::mkdir(&self.blobs_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        let handle = fs::open_with_mode(temp, "wx", 0o600).await?;
        let written = match handle.write_file(content).await {
            Ok(()) => handle.sync().await,
            failed => failed,
        };
        let closed = handle.close().await;
        written.and(closed)?;
        fs::chmod(temp, 0o600).await?;
        fs::rename(temp, target).await
    }

    /// Best effort: delete the blobs no record references. Never while a moved-aside index exists; every sha256-shaped string in
    /// a record this build could not read (or an unknown top-level key) counts as a reference. At load, also clears temp files a
    /// crash left behind.
    async fn sweep_blobs(&self, at_load: bool) {
        let Ok(names) = fs::readdir(&self.blobs_dir).await else { return };
        if at_load {
            // A blob's temp file while it is written: `.<sha256>.<uuid>.tmp`.
            for name in names.iter().filter(|name| re!(r"^\.[0-9a-f]{64}\.[0-9a-f-]{36}\.tmp$").test(name)) {
                let _ = fs::unlink(&path::join(&[&self.blobs_dir, name])).await;
            }
        }
        let mut referenced: HashSet<String> = HashSet::new();
        for record in self.records.borrow().values() {
            referenced.extend(referenced_blobs(record).map(Into::into));
        }
        let kept = json::stringify(&(&*self.rejected.borrow(), &*self.extra.borrow()));
        referenced.extend(re!("[0-9a-f]{64}", "g").match_strs(&kept).into_iter().map(Into::into));
        let unreferenced: Vec<&String> = names.iter().filter(|name| is_secret_blob_sha256(name) && !referenced.contains(*name)).collect();
        if unreferenced.is_empty() {
            return;
        }
        if self.has_moved_aside_index().await {
            if at_load {
                self.logger.warn(&format!(
                    "Not deleting unused secret file content while a moved-aside {SECRET_VAULT_INDEX_FILE} exists in {}; \
                     restore or delete it to let the vault clean up.",
                    self.dir
                ));
            }
            return;
        }
        for name in unreferenced {
            if let Err(error) = fs::unlink(&path::join(&[&self.blobs_dir, name])).await
                && error_code(&error) != "ENOENT"
            {
                self.logger.warn(&format!("Could not delete unused secret file content ({}).", error_code(&error)));
            }
        }
    }

    /// True when a `vaults.json.corrupt-*` exists, or when that cannot be told.
    async fn has_moved_aside_index(&self) -> bool {
        let names = fs::readdir(&self.dir).await;
        names.map_or(true, |names| names.iter().any(|name| name.starts_with(&moved_aside_prefix())))
    }

    async fn quarantine(&self, detail: &str) {
        let stamp = (self.now)().to_json().unwrap_or_default().replace([':', '.'], "-");
        let mut aside = path::join(&[&self.dir, &format!("{}{stamp}", moved_aside_prefix())]);
        if fs::stat(&aside).await.is_ok() {
            aside = format!("{aside}-{}", str16::slice(&crypto::random_uuid(), 0, 8));
        }
        if let Err(error) = fs::rename(&self.index_file, &aside).await {
            self.block(format!("{SECRET_VAULT_INDEX_FILE} is corrupt ({detail}) and could not be moved aside ({})", error_code(&error)));
            return;
        }
        self.logger.warn(&format!("{SECRET_VAULT_INDEX_FILE} is corrupt ({detail}); moved it to {aside} and started with no vaults."));
    }

    fn block(&self, reason: String) {
        *self.blocked_reason.borrow_mut() = Some(reason.clone());
        self.logger.error(&format!("{reason}. Secret files are read-only until it is fixed and the daemon restarts."));
    }
}

/// A `SECRET_FILES_ERROR`.
fn failed(message: impl Into<String>) -> Error {
    SecretVaultStoreError::new(SecretVaultStoreErrorCode::SecretFilesError, message).into()
}

/// Every blob a record points at: its managed files' versions and its retired files' kept history.
fn referenced_blobs(record: &VaultRecord) -> impl Iterator<Item = &str> {
    let files = record.files.iter().chain(record.retired.iter().flatten());
    files.flat_map(|file| &file.versions).map(|version| version.sha256.as_str())
}

fn new_version_id() -> String {
    format!("v_{}", base64::encode_url(crypto::random_bytes(16)))
}

/// Equal as JSON whatever the order of the keys, `updatedAt` aside.
fn same_but_updated_at(a: &VaultRecord, b: &VaultRecord) -> bool {
    let json = |record: &VaultRecord| json::to_value(&VaultRecord { updated_at: String::new(), ..record.clone() });
    json::deep_equal(&json(a), &json(b))
}

fn error_code(error: &Error) -> &str {
    error.code().unwrap_or("unknown error")
}

/// TS's private `copyUpdatedBy`: the wire author as the persisted one (what `put_content` stores; public for the fake store).
pub fn copy_updated_by(updated_by: &SecretFileUpdatedBy) -> SecretVaultUpdatedByRecord {
    SecretVaultUpdatedByRecord {
        kind: match updated_by.kind {
            SecretFileUpdatedByKind::User => SecretVaultUpdatedByKind::User,
            SecretFileUpdatedByKind::Agent => SecretVaultUpdatedByKind::Agent,
        },
        thread_id: updated_by.thread_id.clone(),
        project_name: updated_by.project_name.clone(),
        extra: Map::new(),
    }
}

#[cfg(test)]
#[path = "vault_store_test.rs"]
mod vault_store_test;
