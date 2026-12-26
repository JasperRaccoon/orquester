//! Port of apps/daemon/src/agent-profile/infra/stash.ts
//!
//! The stash (spec §4.4): where an item goes when it is turned off on an agent that has no native "off" for its kind (Claude hooks and
//! commands, Grok hooks, OpenCode commands and plugin files). Off moves the item here exactly as it was; on moves it back, byte for byte.
//!
//! Layout: `<dir>/<agent>/<kind>/<encoded id>/`
//!   - `manifest.json`: the entry's fields (0600);
//!   - `payload`: the moved file or directory itself (its own modes kept), present only for a `path` entry. A `fragment` entry (a hook's
//!     JSON object, removed from its settings group) carries its data in the manifest and has no payload.
//!
//! The encoded id is the id in base64url (`~<sha256>` when that would be too long for a directory name); the manifest holds the real id.
//! Directories are 0700. One entry per id: stashing an id that is already stashed is refused.
use orq_agent_profile_infra_1::agent_profile::adapters::types::ProfileLogger;
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_1::agent_profile::infra::names::assert_safe_segment;
use orq_agent_profile_infra_1::agent_profile::infra::tree::{move_entry, path_kind};
use orq_api_5::api_pkg::agent_profile::ProfileItemKind;
use rt::crypto::sha256_hex;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::intl::locale_compare;
use rt::json::{self, Map, Value};
use rt::path;
use rt::sort::sort_by;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

const MANIFEST: &str = "manifest.json";
const PAYLOAD: &str = "payload";
/// Longest encoded id used as it is; longer ones are hashed.
const MAX_ENCODED_ID: usize = 200;

/// Where the item goes back to on "on".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum StashOriginal {
    Path { path: String },
    /// A hook entry: the adapter's own JSON (the handler plus where it came from: event, matcher).
    Fragment { data: Value },
}
impl StashOriginal {
    /// `original.path` of a `path` entry.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Path { path } => Some(path),
            Self::Fragment { .. } => None,
        }
    }
    /// `original.data` of a `fragment` entry.
    pub fn data(&self) -> Option<&Value> {
        match self {
            Self::Path { .. } => None,
            Self::Fragment { data } => Some(data),
        }
    }
}

/// `manifest.json`, as written.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StashManifest {
    /// Always 1.
    version: i64,
    agent: String,
    kind: ProfileItemKind,
    id: String,
    name: String,
    stashed_at: String,
    original: StashOriginal,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<Map<String, Value>>,
}
impl StashManifest {
    fn into_entry(self, dir: String, payload_path: Option<String>) -> StashEntry {
        let Self { version: _, agent, kind, id, name, stashed_at, original, meta } = self;
        StashEntry { agent, kind, id, name, stashed_at, original, meta, dir, payload_path }
    }
}

/// `manifest.json` (whose `version` is always 1) plus where it lives on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct StashEntry {
    pub agent: String,
    pub kind: ProfileItemKind,
    pub id: String,
    pub name: String,
    /// ISO time.
    pub stashed_at: String,
    pub original: StashOriginal,
    /// Anything else the adapter wants back on restore (a description for the snapshot, …).
    pub meta: Option<Map<String, Value>>,
    /// The entry's directory.
    pub dir: String,
    /// `<dir>/payload` for a `path` entry (read it for the snapshot's name/description); `None` for a fragment.
    pub payload_path: Option<String>,
}

#[derive(Clone, Default)]
pub struct ProfileStashOptions {
    /// `agent_profile_stash_dir(appdir)`.
    pub dir: String,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Told (`warn`) about entries [`ProfileStash::list`] skipped.
    pub logger: Option<Rc<dyn ProfileLogger>>,
}

/// The directory name an id is stored under.
fn encode_stash_id(id: &str) -> String {
    let encoded = rt::base64::encode_url(id);
    // `~` is outside base64url's alphabet, so a hashed name never collides with an encoded one.
    if encoded.len() <= MAX_ENCODED_ID { encoded } else { format!("~{}", sha256_hex(id)) }
}

/// The manifest if `value` is a well-formed one; unknown extra fields are dropped.
fn parse_manifest(value: &Value) -> Option<StashManifest> {
    let record = value.as_object().filter(|record| record.get("version").and_then(json::num) == Some(1.0))?;
    let text = |field: &str| record.get(field)?.as_str().map(str::to_owned);
    let original = record.get("original")?.as_object()?;
    let original = match original.get("type")?.as_str()? {
        "path" => StashOriginal::Path { path: original.get("path")?.as_str()?.to_owned() },
        "fragment" => StashOriginal::Fragment { data: original.get("data")?.clone() },
        _ => return None,
    };
    Some(StashManifest {
        version: 1,
        agent: text("agent")?,
        kind: ProfileItemKind::from_name(&text("kind")?)?,
        id: text("id")?,
        name: text("name")?,
        stashed_at: text("stashedAt")?,
        original,
        meta: json::record(record.get("meta")).cloned(),
    })
}

/// Shared as `Rc<ProfileStash>`; all its state is on disk.
pub struct ProfileStash {
    pub dir: String,
    now: Rc<dyn Fn() -> Date>,
    logger: Option<Rc<dyn ProfileLogger>>,
}

impl ProfileStash {
    pub fn new(options: ProfileStashOptions) -> Self {
        Self { dir: options.dir, now: options.now.unwrap_or_else(|| Rc::new(Date::now)), logger: options.logger }
    }

    /// The directory an entry lives in (whether or not it exists).
    fn entry_dir(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<String> {
        assert_safe_segment(agent)?;
        Ok(path::join(&[&self.dir, agent, kind.as_str(), &encode_stash_id(id)]))
    }

    /// Turns an item off by moving the file or directory at `original_path` (a symlink moves as the link) into a new entry; restore puts
    /// it back there. Refuses with 409 `PROFILE_CONFLICT` when `id` is already stashed: to replace it, [`Self::remove`] the old entry
    /// first. Fails with `ITEM_NOT_FOUND` when nothing is at `original_path`.
    pub async fn stash_path(
        &self,
        agent: &str,
        kind: ProfileItemKind,
        id: &str,
        name: &str,
        original_path: &str,
        meta: Option<Map<String, Value>>,
    ) -> rt::Result<StashEntry> {
        let dir = self.entry_dir(agent, kind, id)?;
        if path_kind(original_path).await?.is_none() {
            return Err(profile_errors::not_found(id).into());
        }
        let manifest = self.manifest(agent, kind, id, name, StashOriginal::Path { path: original_path.to_owned() }, meta)?;
        self.create(&dir, &manifest).await?;
        let payload_path = path::join(&[&dir, PAYLOAD]);
        if let Err(error) = move_entry(original_path, &payload_path).await {
            let _ = fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await;
            return Err(error);
        }
        Ok(manifest.into_entry(dir, Some(payload_path)))
    }

    /// Turns off an item that is a piece of a shared file (a hook entry): keeps `data` in a new entry. The caller removes the piece from
    /// its file afterwards. Refuses like [`Self::stash_path`].
    pub async fn stash_fragment(
        &self,
        agent: &str,
        kind: ProfileItemKind,
        id: &str,
        name: &str,
        data: Value,
        meta: Option<Map<String, Value>>,
    ) -> rt::Result<StashEntry> {
        let dir = self.entry_dir(agent, kind, id)?;
        let manifest = self.manifest(agent, kind, id, name, StashOriginal::Fragment { data }, meta)?;
        self.create(&dir, &manifest).await?;
        Ok(manifest.into_entry(dir, None))
    }

    /// Every readable entry of `agent`, sorted by kind then name. Tolerant: an entry without a readable manifest, or a `path` entry whose
    /// payload is gone, is skipped with a warning: the snapshot never fails over the stash.
    pub async fn list(&self, agent: &str) -> rt::Result<Vec<StashEntry>> {
        assert_safe_segment(agent)?;
        let mut entries = Vec::new();
        for name in list_dirs(&path::join(&[&self.dir, agent])).await {
            let kind_dir = path::join(&[&self.dir, agent, &name]);
            let Some(kind) = ProfileItemKind::from_name(&name) else {
                self.warn(&format!("agent-profile stash: skipping unknown kind directory {kind_dir}"));
                continue;
            };
            for encoded in list_dirs(&kind_dir).await {
                if let Some(entry) = self.read(&path::join(&[&kind_dir, &encoded]), agent, kind, false).await? {
                    entries.push(entry);
                }
            }
        }
        sort_by(&mut entries, |a, b| {
            locale_compare(a.kind.as_str(), b.kind.as_str()).then_with(|| locale_compare(&a.name, &b.name)).then_with(|| locale_compare(&a.id, &b.id))
        });
        Ok(entries)
    }

    /// One entry, or `None` when it is absent or unreadable.
    pub async fn get(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<Option<StashEntry>> {
        let dir = self.entry_dir(agent, kind, id)?;
        if path_kind(&dir).await?.is_none() {
            return Ok(None);
        }
        self.read(&dir, agent, kind, false).await
    }

    /// Turns a `path` entry back on: moves its payload back to the original path and deletes the entry. Fails with `ITEM_NOT_FOUND` for no
    /// such entry (or a fragment entry), and 409 `STASH_CONFLICT` when something now occupies the original path: the entry is then left
    /// as it was. Answers the path restored.
    pub async fn restore_path(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<String> {
        let Some(StashEntry { original: StashOriginal::Path { path: target }, payload_path: Some(payload_path), dir, .. }) = self.get(agent, kind, id).await?
        else {
            return Err(profile_errors::not_found(id).into());
        };
        if path_kind(&target).await?.is_some() {
            return Err(profile_errors::stash_conflict(&target).into());
        }
        fs::mkdir(&path::dirname(&target), MkdirOptions::RECURSIVE).await?;
        move_entry(&payload_path, &target).await?;
        fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await?;
        Ok(target)
    }

    /// Deletes an entry for good (delete of an item that is off). Answers whether one was there.
    pub async fn remove(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<bool> {
        let dir = self.entry_dir(agent, kind, id)?;
        if path_kind(&dir).await?.is_none() {
            return Ok(false);
        }
        fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await?;
        Ok(true)
    }

    fn manifest(
        &self,
        agent: &str,
        kind: ProfileItemKind,
        id: &str,
        name: &str,
        original: StashOriginal,
        meta: Option<Map<String, Value>>,
    ) -> rt::Result<StashManifest> {
        let stashed_at = (self.now)().to_iso_string()?;
        Ok(StashManifest { version: 1, agent: agent.to_owned(), kind, id: id.to_owned(), name: name.to_owned(), stashed_at, original, meta })
    }

    /// Makes the entry directory (its non-recursive `mkdir` is the "already stashed" check) and writes the manifest. A leftover that is
    /// not a usable entry (a crash between the two, or before the payload moved) is cleared and replaced rather than blocking the id
    /// forever.
    async fn create(&self, dir: &str, manifest: &StashManifest) -> rt::Result<()> {
        let private = MkdirOptions::new().mode(0o700);
        fs::mkdir(&path::dirname(dir), private.clone().recursive(true)).await?;
        if let Err(error) = fs::mkdir(dir, private.clone()).await {
            if error.code() != Some("EEXIST") {
                return Err(error);
            }
            if self.read(dir, &manifest.agent, manifest.kind, true).await?.is_some() {
                let message = format!("\"{}\" already has a turned-off copy. Delete that copy before turning this one off.", manifest.name);
                return Err(profile_errors::conflict_with(message).into());
            }
            fs::rm(dir, RmOptions::RECURSIVE_FORCE).await?;
            fs::mkdir(dir, private).await?;
        }
        let text = format!("{}\n", json::stringify_pretty(manifest, 2));
        let written = fs::write_file_with(&path::join(&[dir, MANIFEST]), text, WriteFileOptions::new().mode(0o600).flag("wx")).await;
        if written.is_err() {
            let _ = fs::rm(dir, RmOptions::RECURSIVE_FORCE).await;
        }
        written
    }

    async fn read(&self, dir: &str, agent: &str, kind: ProfileItemKind, quiet: bool) -> rt::Result<Option<StashEntry>> {
        let skip = |why: &str| {
            if !quiet {
                self.warn(&format!("agent-profile stash: skipping {dir}: {why}"));
            }
            Ok(None)
        };
        let manifest = match fs::read_file_to_string(&path::join(&[dir, MANIFEST])).await.and_then(|text| json::parse(&text)) {
            Ok(value) => parse_manifest(&value),
            Err(error) => return skip(error.message()),
        };
        let Some(manifest) = manifest else { return skip("the manifest is not a stash manifest") };
        if manifest.agent != agent || manifest.kind != kind {
            return skip(&format!("the manifest names {}/{}", manifest.agent, manifest.kind));
        }
        if matches!(manifest.original, StashOriginal::Fragment { .. }) {
            return Ok(Some(manifest.into_entry(dir.to_owned(), None)));
        }
        let payload_path = path::join(&[dir, PAYLOAD]);
        if path_kind(&payload_path).await?.is_none() {
            return skip("its payload is missing");
        }
        Ok(Some(manifest.into_entry(dir.to_owned(), Some(payload_path))))
    }

    fn warn(&self, message: &str) {
        if let Some(logger) = &self.logger {
            logger.warn(message);
        }
    }
}

/// Visible subdirectory names of `dir`; empty when it does not exist.
async fn list_dirs(dir: &str) -> Vec<String> {
    let dirents = fs::readdir_types(dir).await.unwrap_or_default();
    dirents.into_iter().filter(|entry| entry.is_directory() && !entry.name.starts_with('.')).map(|entry| entry.name).collect()
}

#[cfg(test)]
#[path = "stash_test.rs"]
mod stash_test;
