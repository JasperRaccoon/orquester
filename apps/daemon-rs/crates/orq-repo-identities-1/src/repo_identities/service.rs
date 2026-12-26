//! Port of apps/daemon/src/repo-identities/service.ts
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{REPO_ICON_MAX_BYTES, RepoFaviconSource, RepoIconStoredType, RepoIdentity, RepoIdentityChangedPayload};
use orq_config_3::config_pkg::repo_identities::RepoIdentityRecord;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::json::{Map, Value};
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// The contract's refusal codes; they include this daemon's read-only and unexpected-failure answers.
pub use orq_api_5::api_pkg::RepoIdentityErrorCode as RepoIdentityServiceErrorCode;

/// The HTTP status of each code.
const fn status_of(code: RepoIdentityServiceErrorCode) -> i64 {
    use RepoIdentityServiceErrorCode::*;
    match code {
        InvalidRepoKey | InvalidLabel | InvalidEmoji | InvalidIcon | FaviconBadDomain | FaviconBlocked => 400,
        IconTooLarge => 413,
        IconNotFound | FaviconNotFound => 404,
        FaviconUnreachable => 502,
        FaviconBusy => 409,
        RepoIdentitiesUnavailable => 503,
        RepoIdentitiesError => 500,
    }
}

/// A refusal the routes answer verbatim: `status` with `{ code, message }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoIdentityError {
    /// Follows from `code`.
    pub status: i64,
    pub code: RepoIdentityServiceErrorCode,
    pub message: String,
}
impl RepoIdentityError {
    pub fn new(code: RepoIdentityServiceErrorCode, message: impl Into<String>) -> Self {
        Self { status: status_of(code), code, message: message.into() }
    }
}
impl ErrorClass for RepoIdentityError {
    fn name(&self) -> Cow<'static, str> {
        "RepoIdentityError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// A stored image icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoIconContent {
    pub bytes: Vec<u8>,
    pub content_type: RepoIconStoredType,
    pub version: String,
}

/// What [`RepoIdentitiesService::new`] takes.
#[derive(Clone, Default)]
pub struct RepoIdentitiesServiceOptions {
    /// `<appdir>/daemon/repo-identities.json` (`repo_identities_path`).
    pub file: String,
    /// `<appdir>/daemon/repo-icons` (`repo_icons_dir`).
    pub icons_dir: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The events of [`RepoIdentitiesService::lifecycle`].
#[derive(Clone, Default)]
pub struct RepoIdentitiesLifecycle {
    /// "changed": once per change, after the write.
    pub changed: Emitter<RepoIdentityChangedPayload>,
}

/// The daemon-owned repo identities behind `/api/repo-identities` (spec 2026-10-18 §2): a label and an icon per `repoKey`, shared by
/// every client. The `SavedPromptsService` durability model:
///
/// - an in-memory map mirrored to `repo-identities.json` with serialized atomic 0600 writes, each serializing the map when it RUNS, so
///   overlapping mutations never land out of order;
/// - a file that does not parse is MOVED ASIDE (`.corrupt-<stamp>`) and the store starts empty; a file that cannot be read, or a corrupt
///   one that cannot be moved, makes the store read-only for this run (every mutation a 503): nothing is written over it;
/// - records this build cannot read and unknown top-level keys are written back verbatim.
///
/// Image icons are files in `icons_dir` (0700) under a random name (0600), never named from the repo key. A new image's file is written
/// before its record; a replaced or cleared image's file is deleted only after a write that no longer references it succeeded, so the
/// file on disk always names an icon that exists. Files no record (rejected ones included) and no moved-aside file references are swept
/// at load. A record left with neither label nor icon is removed.
///
/// Records are never mutated in place. Shared as `Rc<RepoIdentitiesService>`.
///
/// Arguments TS takes as `unknown` are `&Value`; `Value::Null` stands for an absent one too.
pub struct RepoIdentitiesService {
    records: RefCell<IndexMap<String, RepoIdentityRecord>>,
    pub lifecycle: RepoIdentitiesLifecycle,
    /// The repo keys with a favicon fetch running (spec §3b "Rate"). Kept here, not in the routes, so the lock holds across every server
    /// the routes are registered on (the socket and HTTP).
    pub favicon_fetches: RefCell<IndexSet<String>>,
    /// The tail of the write chain: whether that write landed.
    writes: RefCell<Promise<bool>>,
    /// Why the store is read-only this run.
    blocked_reason: RefCell<Option<String>>,
    /// The file's entries this build cannot read, written back verbatim after the records.
    rejected: RefCell<Vec<Value>>,
    /// The file's unknown top-level keys, written back verbatim.
    extra: RefCell<Map<String, Value>>,
    file: String,
    icons_dir: String,
    logger: Rc<dyn Logger>,
}

impl RepoIdentitiesService {
    /// An empty store; [`RepoIdentitiesService::load`] reads the file.
    pub fn new(options: RepoIdentitiesServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            records: RefCell::default(),
            lifecycle: RepoIdentitiesLifecycle::default(),
            favicon_fetches: RefCell::default(),
            writes: RefCell::new(Promise::resolved(true)),
            blocked_reason: RefCell::default(),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            file: options.file,
            icons_dir: options.icons_dir,
            logger: options.logger.unwrap_or_else(console),
        })
    }

    /// Read the file, then sweep the icon files nothing references. Never fails: a corrupt file is moved aside, an unreadable one makes
    /// the store read-only (see the type's notes).
    pub async fn load(self: &Rc<Self>) {
        todo!()
    }

    /// Every identity, in stored order.
    pub fn list(&self) -> Vec<RepoIdentity> {
        todo!()
    }

    /// One repo's identity.
    pub fn get(&self, repo_key: &str) -> Option<RepoIdentity> {
        todo!()
    }

    /// `null` or blank clears the label. The identity after the change, `None` when nothing is left of it.
    pub async fn set_label(self: &Rc<Self>, repo_key: &Value, label: &Value) -> Result<Option<RepoIdentity>> {
        todo!()
    }

    /// Makes one emoji the repo's icon.
    pub async fn set_emoji(self: &Rc<Self>, repo_key: &Value, emoji: &Value) -> Result<Option<RepoIdentity>> {
        todo!()
    }

    /// Store `bytes` as the repo's image icon. They must sniff as `content_type` (one of the stored types; the routes narrow uploads
    /// further) and fit [`REPO_ICON_MAX_BYTES`].
    pub async fn set_image(
        self: &Rc<Self>,
        repo_key: &Value,
        bytes: &[u8],
        content_type: &Value,
        source: Option<RepoFaviconSource>,
    ) -> Result<Option<RepoIdentity>> {
        todo!()
    }

    /// Back to the default icon (any kind).
    pub async fn clear_icon(self: &Rc<Self>, repo_key: &Value) -> Result<Option<RepoIdentity>> {
        todo!()
    }

    /// The repo's image icon, or `None` when it has none (or its file is gone). Fails only on a bad repo key.
    pub async fn read_icon(&self, repo_key: &Value) -> Result<Option<RepoIconContent>> {
        todo!()
    }
}

/// Every identity change → the `/events` bus, on `REPO_IDENTITIES_CHANNEL`.
pub fn publish_repo_identity_events(service: &RepoIdentitiesService, broadcaster: Rc<dyn EventPublisher>) {
    todo!()
}

/// The wire shape: known fields only, never the icon's `file`, never an unknown stored field.
pub fn to_wire(record: &RepoIdentityRecord) -> RepoIdentity {
    todo!()
}

/// The refusal of an icon over [`REPO_ICON_MAX_BYTES`].
pub fn icon_too_large() -> RepoIdentityError {
    RepoIdentityError::new(RepoIdentityServiceErrorCode::IconTooLarge, format!("An icon is at most {} MB.", REPO_ICON_MAX_BYTES / (1024 * 1024)))
}
