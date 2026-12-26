//! Port of apps/daemon/src/session-profiles/files.ts
//!
//! Agent Profiles, the file helpers the imports, the plugin flow and the export share:
//!
//! - [`measure_tree`]: walks a tree WITHOUT following a symlink and refuses one (and any socket, FIFO or device), and refuses a
//!   tree past its file or byte cap; run before anything is copied into a profile;
//! - [`normalize_profile_modes`]: a copied tree's directories 0700 and files 0600 (0700 when the source was executable: a plugin's
//!   hook script must still run): the profile layout's modes;
//! - [`build_zip`]: an in-memory `.zip` writer (deflate, UTF-8 names, unix modes) for the export; `agent_profile/import/zip.rs`
//!   reads it back with the importer's safety rules.
use rt::date::Date;

/// What [`measure_tree`] refuses to go past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeCaps {
    pub max_files: i64,
    pub max_bytes: i64,
}

/// What a skill copied into a profile may hold.
pub const SKILL_TREE_CAPS: TreeCaps = TreeCaps { max_files: 2000, max_bytes: 50 * 1024 * 1024 };
/// What a plugin copied into a profile's plugin cache may hold.
pub const PLUGIN_TREE_CAPS: TreeCaps = TreeCaps { max_files: 20_000, max_bytes: 200 * 1024 * 1024 };

/// [`measure_tree`]'s answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeSize {
    pub files: i64,
    pub bytes: i64,
}

/// The files and bytes under `root` (a file or a directory, itself `lstat`ed, never followed). A `SessionProfileError` 400
/// `INVALID_ITEM` naming `label` and the first symlink or special file, or the cap passed.
pub async fn measure_tree(root: &str, caps: TreeCaps, label: &str) -> rt::Result<TreeSize> {
    todo!("{root} {caps:?} {label}")
}

/// Directories 0700, files 0600, or 0700 when any execute bit was set. Never follows a symlink (there are none: see
/// [`measure_tree`]).
pub async fn normalize_profile_modes(path: &str) -> rt::Result<()> {
    todo!("{path}")
}

/// One file of a zip: a `/`-separated relative path, its bytes, its unix mode bits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZipEntry {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: i64,
}

/// A `.zip` of `entries` (deflated; stored when that is not smaller), stamped `when` (local time; now when `None`). Regular files
/// only; parents are implied.
pub fn build_zip(entries: &[ZipEntry], when: Option<Date>) -> Vec<u8> {
    todo!("{} {:?}", entries.len(), when.map(|when| when.get_time()))
}
