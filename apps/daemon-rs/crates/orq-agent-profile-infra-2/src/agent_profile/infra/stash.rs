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
use orq_api_5::api_pkg::agent_profile::ProfileItemKind;
use rt::date::Date;
use rt::json::{Map, Value};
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
        todo!()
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
        todo!()
    }

    /// Every readable entry of `agent`, sorted by kind then name. Tolerant: an entry without a readable manifest, or a `path` entry whose
    /// payload is gone, is skipped with a warning: the snapshot never fails over the stash.
    pub async fn list(&self, agent: &str) -> rt::Result<Vec<StashEntry>> {
        todo!()
    }

    /// One entry, or `None` when it is absent or unreadable.
    pub async fn get(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<Option<StashEntry>> {
        todo!()
    }

    /// Turns a `path` entry back on: moves its payload back to the original path and deletes the entry. Fails with `ITEM_NOT_FOUND` for no
    /// such entry (or a fragment entry), and 409 `STASH_CONFLICT` when something now occupies the original path: the entry is then left
    /// as it was. Answers the path restored.
    pub async fn restore_path(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<String> {
        todo!()
    }

    /// Deletes an entry for good (delete of an item that is off). Answers whether one was there.
    pub async fn remove(&self, agent: &str, kind: ProfileItemKind, id: &str) -> rt::Result<bool> {
        todo!()
    }
}
