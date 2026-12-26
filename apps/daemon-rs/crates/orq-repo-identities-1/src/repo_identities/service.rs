//! Port of apps/daemon/src/repo-identities/service.ts
use super::image_sniff::sniff_repo_icon;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    REPO_ICON_MAX_BYTES, REPO_IDENTITIES_CHANNEL, REPO_IDENTITY_CHANGED, RepoFaviconSource, RepoIcon, RepoIconStoredType, RepoIdentity,
    RepoIdentityChangedPayload, is_single_emoji, normalize_repo_label, repo_key_problem, repo_label_problem,
};
use orq_config_3::config_pkg::repo_identities::{
    RepoIconSourceRecord, RepoIdentityIconRecord, RepoIdentityRecord, is_repo_icon_file_name, parse_repo_identities_config,
    repo_icon_file_of_entry,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_3::broadcaster::EventPublisher;
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::path::{basename, dirname, join};
use rt::{ErrorClass, Promise, Result, date, str16};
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

const fn extension(content_type: RepoIconStoredType) -> &'static str {
    match content_type {
        RepoIconStoredType::Png => "png",
        RepoIconStoredType::Jpeg => "jpg",
        RepoIconStoredType::Webp => "webp",
        RepoIconStoredType::Svg => "svg",
        RepoIconStoredType::Ico => "ico",
    }
}

/// What [`RepoIdentitiesService::commit`] changes: a field left out (`None`) stays, `Some(None)` removes it.
#[derive(Default)]
struct Changes {
    label: Option<Option<String>>,
    icon: Option<Option<RepoIdentityIconRecord>>,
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
        self.records.borrow_mut().clear();
        self.rejected.borrow_mut().clear();
        *self.extra.borrow_mut() = Map::new();
        *self.blocked_reason.borrow_mut() = None;
        let text = match fs::read_file_to_string(&self.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return self.sweep_orphan_icons().await,
            Err(error) => {
                let code = error.code().unwrap_or("unknown error");
                return self.block(format!("repo-identities.json could not be read ({code})"), &error.to_string());
            }
        };
        let parsed = match json::parse(&text).and_then(|value| parse_repo_identities_config(&value)) {
            Ok(parsed) => parsed,
            // No sweep: the icons the moved-aside file names stay, so it can still be restored.
            Err(error) => return self.quarantine(error.message()).await,
        };
        for record in parsed.identities {
            self.records.borrow_mut().insert(record.repo_key.clone(), record);
        }
        let unread = parsed.rejected.len();
        *self.rejected.borrow_mut() = parsed.rejected;
        *self.extra.borrow_mut() = parsed.extra;
        if unread > 0 {
            self.logger.warn(&format!(
                "repo-identities.json: {unread} identit(ies) this build cannot read (malformed, a newer \
                 shape, or a repeated repo key) are not listed; they stay in the file untouched."
            ));
        }
        self.sweep_orphan_icons().await;
    }

    /// Every identity, in stored order.
    pub fn list(&self) -> Vec<RepoIdentity> {
        self.records.borrow().values().map(to_wire).collect()
    }

    /// One repo's identity.
    pub fn get(&self, repo_key: &str) -> Option<RepoIdentity> {
        self.records.borrow().get(repo_key).map(to_wire)
    }

    /// `null` or blank clears the label. The identity after the change, `None` when nothing is left of it.
    pub async fn set_label(self: &Rc<Self>, repo_key: &Value, label: &Value) -> Result<Option<RepoIdentity>> {
        let key = require_repo_key(repo_key)?;
        if !label.is_null() && !label.is_string() {
            return refuse(RepoIdentityServiceErrorCode::InvalidLabel, "The label must be a string, or null to clear it.");
        }
        let next = normalize_repo_label(label.as_str());
        if let Some(problem) = next.as_deref().and_then(repo_label_problem) {
            return refuse(RepoIdentityServiceErrorCode::InvalidLabel, problem);
        }
        self.require_writable()?;
        let current = self.record(key);
        if current.as_ref().and_then(|record| record.label.as_ref()) == next.as_ref() {
            return Ok(current.as_ref().map(to_wire));
        }
        Ok(self.commit(key, Changes { label: Some(next), icon: None }).await)
    }

    /// Makes one emoji the repo's icon.
    pub async fn set_emoji(self: &Rc<Self>, repo_key: &Value, emoji: &Value) -> Result<Option<RepoIdentity>> {
        let key = require_repo_key(repo_key)?;
        let value = str16::trim(emoji.as_str().unwrap_or(""));
        if !is_single_emoji(value) {
            return refuse(RepoIdentityServiceErrorCode::InvalidEmoji, "Enter exactly one emoji.");
        }
        self.require_writable()?;
        if let Some(current) = self.record(key)
            && matches!(&current.icon, Some(RepoIdentityIconRecord::Emoji { value: stored, .. }) if stored == value)
        {
            return Ok(Some(to_wire(&current)));
        }
        let icon = RepoIdentityIconRecord::Emoji { value: value.to_owned(), extra: Map::new() };
        Ok(self.commit(key, Changes { label: None, icon: Some(Some(icon)) }).await)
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
        use RepoIdentityServiceErrorCode::InvalidIcon;
        let key = require_repo_key(repo_key)?;
        let Some(content_type) = content_type.as_str().and_then(RepoIconStoredType::from_name) else {
            return refuse(InvalidIcon, "The icon must be a PNG, JPEG, WebP or SVG image.");
        };
        if bytes.len() > REPO_ICON_MAX_BYTES {
            return Err(icon_too_large().into());
        }
        if bytes.is_empty() {
            return refuse(InvalidIcon, "The icon file is empty.");
        }
        match sniff_repo_icon(bytes) {
            Some(sniffed) if sniffed == content_type => {}
            Some(sniffed) => {
                return refuse(InvalidIcon, format!("The file is a {} image, not {}.", describe_type(sniffed), describe_type(content_type)));
            }
            None => {
                return refuse(InvalidIcon, format!("The file is not a valid {} image.", describe_type(content_type)));
            }
        }
        self.require_writable()?;
        let file = format!("{}.{}", rt::crypto::random_uuid(), extension(content_type));
        let version = rt::crypto::sha256_hex(bytes)[..16].to_owned();
        let path = join(&[&self.icons_dir, &file]);
        let stored = async {
            fs::mkdir(&self.icons_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
            fs::write_file_with(&path, bytes, WriteFileOptions::new().flag("wx").mode(0o600)).await
        };
        if let Err(error) = stored.await {
            let _ = fs::unlink(&path).await;
            let code = error.code().unwrap_or("write failed");
            return refuse(RepoIdentityServiceErrorCode::RepoIdentitiesError, format!("Cannot store the icon ({code})."));
        }
        // `commit` reads the record after the await, so a change made meanwhile is kept.
        let source = source.map(|source| RepoIconSourceRecord { kind: "favicon".to_owned(), domain: source.domain, extra: Map::new() });
        let icon = RepoIdentityIconRecord::Image { file, content_type, version, source, extra: Map::new() };
        Ok(self.commit(key, Changes { label: None, icon: Some(Some(icon)) }).await)
    }

    /// Back to the default icon (any kind).
    pub async fn clear_icon(self: &Rc<Self>, repo_key: &Value) -> Result<Option<RepoIdentity>> {
        let key = require_repo_key(repo_key)?;
        self.require_writable()?;
        let Some(current) = self.record(key) else {
            return Ok(None);
        };
        if current.icon.is_none() {
            return Ok(Some(to_wire(&current)));
        }
        Ok(self.commit(key, Changes { label: None, icon: Some(None) }).await)
    }

    /// The repo's image icon, or `None` when it has none (or its file is gone). Fails only on a bad repo key.
    pub async fn read_icon(&self, repo_key: &Value) -> Result<Option<RepoIconContent>> {
        let key = require_repo_key(repo_key)?;
        let Some(RepoIdentityIconRecord::Image { file, content_type, version, .. }) = self.record(key).and_then(|record| record.icon) else {
            return Ok(None);
        };
        if !is_repo_icon_file_name(&file) {
            return Ok(None);
        }
        let read = fs::read_file(&join(&[&self.icons_dir, &file])).await;
        Ok(read.ok().map(|bytes| RepoIconContent { bytes, content_type, version }))
    }

    fn record(&self, repo_key: &str) -> Option<RepoIdentityRecord> {
        self.records.borrow().get(repo_key).cloned()
    }

    /// Apply `changes` to the record (created if absent), remove it if neither label nor icon is left, write, then delete a
    /// no-longer-referenced image file once the write landed, and emit. Synchronous up to the write, so the record read is the one
    /// changed.
    async fn commit(self: &Rc<Self>, repo_key: &str, changes: Changes) -> Option<RepoIdentity> {
        let current = self.record(repo_key);
        let mut next = current.clone().unwrap_or_else(|| RepoIdentityRecord { repo_key: repo_key.to_owned(), ..Default::default() });
        next.updated_at = date::now_iso();
        if let Some(label) = changes.label {
            next.label = label;
        }
        let mut replaced_file = None;
        if let Some(icon) = changes.icon {
            if let Some(RepoIdentityIconRecord::Image { file, .. }) = current.and_then(|record| record.icon) {
                replaced_file = Some(file);
            }
            next.icon = icon;
        }
        let removed = next.label.is_none() && next.icon.is_none();
        if removed {
            self.records.borrow_mut().shift_remove(repo_key);
        } else {
            next.note_keys();
            self.records.borrow_mut().insert(repo_key.to_owned(), next.clone());
        }
        let written = self.persist().await;
        if written && let Some(file) = replaced_file {
            self.delete_icon_file(&file).await;
        }
        let identity = (!removed).then(|| to_wire(&next));
        let payload = match &identity {
            Some(identity) => RepoIdentityChangedPayload::Changed { identity: identity.clone() },
            None => RepoIdentityChangedPayload::Deleted { repo_key: repo_key.to_owned(), deleted: true },
        };
        self.lifecycle.changed.emit(&payload);
        identity
    }

    fn require_writable(&self) -> Result<()> {
        match &*self.blocked_reason.borrow() {
            Some(reason) => refuse(
                RepoIdentityServiceErrorCode::RepoIdentitiesUnavailable,
                format!("Repo icons and labels are read-only: {reason}. Nothing is saved until the file is fixed and the daemon restarts."),
            ),
            None => Ok(()),
        }
    }

    fn block(&self, reason: String, error: &str) {
        *self.blocked_reason.borrow_mut() = Some(reason.clone());
        self.logger.error(&format!("{reason}: {error}. Repo identities are read-only until it is fixed and the daemon restarts."));
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, date::now_iso().replace([':', '.'], "-"));
        if let Err(error) = fs::rename(&self.file, &aside).await {
            let code = error.code().unwrap_or("unknown error");
            return self.block(format!("repo-identities.json is corrupt and could not be moved aside ({code})"), &format!("{detail}; {error}"));
        }
        self.logger.warn(&format!("repo-identities.json is corrupt ({detail}); moved it to {aside} and started with no repo identities."));
    }

    /// Best effort: delete the icon files no record (read or rejected) and no moved-aside file names. Only generated names are touched.
    async fn sweep_orphan_icons(&self) {
        let Ok(names) = fs::readdir(&self.icons_dir).await else {
            return;
        };
        let mut referenced: IndexSet<String> = IndexSet::new();
        for record in self.records.borrow().values() {
            if let Some(RepoIdentityIconRecord::Image { file, .. }) = &record.icon {
                referenced.insert(file.clone());
            }
        }
        referenced.extend(self.rejected.borrow().iter().filter_map(repo_icon_file_of_entry));
        let unreferenced: Vec<String> = names.into_iter().filter(|name| is_repo_icon_file_name(name) && !referenced.contains(name)).collect();
        if unreferenced.is_empty() {
            return;
        }
        // A moved-aside file this run cannot read might name any of them: keep them all.
        let Some(aside_texts) = self.read_moved_aside_files().await else {
            return;
        };
        for name in unreferenced {
            // Moved-aside files are kept for restoring by hand (corrupt, or a newer build's version), so the icons they mention stay. A
            // lenient text match: such a file need not parse.
            if !aside_texts.iter().any(|text| text.contains(&name)) {
                self.delete_icon_file(&name).await;
            }
        }
    }

    /// The text of every `repo-identities.json.corrupt-*` beside the store, or `None` if one cannot be read.
    async fn read_moved_aside_files(&self) -> Option<Vec<String>> {
        let prefix = format!("{}.corrupt-", basename(&self.file));
        let directory = dirname(&self.file);
        let texts = async {
            let names = fs::readdir(&directory).await?;
            let paths = names.into_iter().filter(|name| name.starts_with(&prefix)).map(|name| join(&[&directory, &name]));
            rt::promise::all(paths.map(|path| async move { fs::read_file_to_string(&path).await })).await
        };
        match texts.await {
            Ok(texts) => Some(texts),
            Err(error) => {
                self.logger.warn(&format!("Not sweeping unused repo icons: a moved-aside repo-identities.json could not be read ({error})."));
                None
            }
        }
    }

    async fn delete_icon_file(&self, file: &str) {
        if !is_repo_icon_file_name(file) {
            return;
        }
        if let Err(error) = fs::unlink(&join(&[&self.icons_dir, file])).await
            && error.code() != Some("ENOENT")
        {
            self.logger.warn(&format!("Could not delete repo icon {file}: {error}"));
        }
    }

    /// Write the whole store (0600): the records, then the entries this build could not read and the unknown top-level keys, verbatim.
    /// Chained; each write serializes the map when it runs. Resolves whether THIS write landed; a failure is logged, not returned: memory
    /// stays authoritative and the next write catches the file up.
    fn persist(self: &Rc<Self>) -> Promise<bool> {
        let (this, before) = (self.clone(), self.writes.borrow().clone());
        let write = rt::spawn(async move {
            before.await;
            if this.blocked_reason.borrow().is_some() {
                return false;
            }
            let mut identities: Vec<Value> = this.records.borrow().values().map(json::to_value).collect();
            identities.extend(this.rejected.borrow().iter().cloned());
            let mut data = Map::from_iter([("version".to_owned(), 1.into()), ("identities".to_owned(), Value::Array(identities))]);
            data.extend(this.extra.borrow().clone());
            json::order_keys(&mut data);
            let text = format!("{}\n", json::stringify_pretty(&data, 2));
            match write_file_atomic(&this.file, &text, 0o600, true, WriteFileAtomicOptions::default()).await {
                Ok(()) => true,
                Err(error) => {
                    this.logger.error(&format!("Failed to persist repo identities {error:?}"));
                    false
                }
            }
        });
        *self.writes.borrow_mut() = write.clone();
        write
    }
}

/// Every identity change → the `/events` bus, on `REPO_IDENTITIES_CHANNEL`.
pub fn publish_repo_identity_events(service: &RepoIdentitiesService, broadcaster: Rc<dyn EventPublisher>) {
    service.lifecycle.changed.on(move |payload| broadcaster.publish(REPO_IDENTITIES_CHANNEL, REPO_IDENTITY_CHANGED, json::to_value(payload)));
}

/// The wire shape: known fields only, never the icon's `file`, never an unknown stored field.
pub fn to_wire(record: &RepoIdentityRecord) -> RepoIdentity {
    RepoIdentity {
        repo_key: record.repo_key.clone(),
        label: record.label.clone(),
        icon: record.icon.as_ref().map(icon_to_wire),
        updated_at: record.updated_at.clone(),
    }
}

fn icon_to_wire(icon: &RepoIdentityIconRecord) -> RepoIcon {
    match icon {
        RepoIdentityIconRecord::Emoji { value, .. } => RepoIcon::Emoji { value: value.clone() },
        RepoIdentityIconRecord::Image { content_type, version, source, .. } => RepoIcon::Image {
            content_type: *content_type,
            version: version.clone(),
            source: source.as_ref().map(|source| RepoFaviconSource { domain: source.domain.clone() }),
        },
    }
}

fn refuse<T>(code: RepoIdentityServiceErrorCode, message: impl Into<String>) -> Result<T> {
    Err(RepoIdentityError::new(code, message).into())
}

fn require_repo_key(repo_key: &Value) -> Result<&str> {
    let key = repo_key.as_str().unwrap_or("");
    match repo_key_problem(key) {
        Some(problem) => refuse(RepoIdentityServiceErrorCode::InvalidRepoKey, problem),
        None => Ok(key),
    }
}

/// The refusal of an icon over [`REPO_ICON_MAX_BYTES`].
pub fn icon_too_large() -> RepoIdentityError {
    RepoIdentityError::new(RepoIdentityServiceErrorCode::IconTooLarge, format!("An icon is at most {} MB.", REPO_ICON_MAX_BYTES / (1024 * 1024)))
}

const fn describe_type(content_type: RepoIconStoredType) -> &'static str {
    match content_type {
        RepoIconStoredType::Png => "PNG",
        RepoIconStoredType::Jpeg => "JPEG",
        RepoIconStoredType::Webp => "WebP",
        RepoIconStoredType::Svg => "SVG",
        RepoIconStoredType::Ico => "ICO",
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
