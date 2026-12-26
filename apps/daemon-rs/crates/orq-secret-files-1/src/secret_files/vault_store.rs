//! Port of apps/daemon/src/secret-files/vault-store.ts
//!
//! The secret-files vault store (spec §3): `<appdir>/daemon/secret-files/` (dir 0700) holding `vaults.json` (0600, a tolerant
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
use orq_api_5::api_pkg::{SecretFileUpdatedBy, SecretFileUpdatedByKind};
use orq_config_3::config_pkg::{
    SECRET_BLOBS_DIR_NAME, SECRET_VAULT_INDEX_FILE, SecretVaultCloneRecordConfig, SecretVaultFileRecordConfig, SecretVaultFileVersionRecord,
    SecretVaultRecordConfig, SecretVaultUpdatedByKind, SecretVaultUpdatedByRecord, secret_vault_key,
};
use rt::console::{Logger, console};
use rt::date::Date;
use rt::json::{Map, Value};
use rt::{ErrorClass, LocalBoxFuture, Promise, path};
use std::borrow::Cow;
use std::cell::RefCell;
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
        todo!()
    }

    /// False after an unreadable index: every `update` fails with SECRET_FILES_UNAVAILABLE.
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
        todo!()
    }

    /// The content of a version (by its sha256). SECRET_FILES_ERROR when the blob is gone or damaged.
    pub async fn read_content(&self, sha256: &str) -> rt::Result<Vec<u8>> {
        todo!()
    }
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
