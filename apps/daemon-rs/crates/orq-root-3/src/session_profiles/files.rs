//! Port of apps/daemon/src/session-profiles/files.ts
//!
//! Agent Profiles, the file helpers the imports, the plugin flow and the export share:
//!
//! - [`measure_tree`]: walks a tree WITHOUT following a symlink and refuses one (and any socket, FIFO or device), and refuses a
//!   tree past its file or byte cap; run before anything is copied into a profile. A `.git` at the root is left out: it is the
//!   checkout's, not the item's;
//! - [`normalize_profile_modes`]: a copied tree's directories 0700 and files 0600 (0700 when the source was executable: a plugin's
//!   hook script must still run): the profile layout's modes;
//! - [`build_zip`]: an in-memory `.zip` writer (deflate, UTF-8 names, unix modes) for the export; `agent_profile/import/zip.rs`
//!   reads it back with the importer's safety rules.
use super::errors::session_profile_errors as errors;
use super::layout::{PROFILE_DIR_MODE, PROFILE_FILE_MODE};
use crate::zip_records::{ZipEntryRecords, dos_date_time, u16_le, u32_le, zip_entry_records};
use rt::date::Date;
use rt::zlib::{ZlibOptions, deflate_raw_sync};
use rt::{fs, num, path, sort};

/// What [`measure_tree`] refuses to go past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeCaps {
    pub max_files: i64,
    pub max_bytes: i64,
}

/// What a checkout's root holds besides the item: its history, and a config whose remote URL can carry a token.
pub const CHECKOUT_ENTRY: &str = ".git";

/// What a skill copied into a profile may hold.
pub const SKILL_TREE_CAPS: TreeCaps = TreeCaps { max_files: 2000, max_bytes: 50 * 1024 * 1024 };
/// What a plugin copied into a profile's plugin cache may hold.
pub const PLUGIN_TREE_CAPS: TreeCaps = TreeCaps { max_files: 20_000, max_bytes: 200 * 1024 * 1024 };

/// Walks `root` (a file or a directory, itself `lstat`ed, never followed). A `SessionProfileError` 400
/// `INVALID_ITEM` naming `label` and the first symlink or special file, or the cap passed.
pub async fn measure_tree(root: &str, caps: TreeCaps, label: &str) -> rt::Result<()> {
    let (mut files, mut bytes) = (0, 0);
    // Depth first, in order: the next one to visit is the last.
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((path, rel)) = pending.pop() {
        let shown = if rel.is_empty() { "." } else { &rel };
        let st = fs::lstat(&path).await?;
        if st.is_symbolic_link() {
            return Err(errors::invalid_item(format!("{label}: \"{shown}\" is a symlink; symlinks are not copied into a profile.")).into());
        }
        if st.is_directory() {
            let mut names = fs::readdir(&path).await?;
            sort::sort(&mut names);
            for name in names.into_iter().rev().filter(|name| !rel.is_empty() || name != CHECKOUT_ENTRY) {
                let inner = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                pending.push((path::join(&[&path, &name]), inner));
            }
            continue;
        }
        if !st.is_file() {
            return Err(errors::invalid_item(format!("{label}: \"{shown}\" is not a file or folder.")).into());
        }
        files += 1;
        bytes += st.size;
        if files > caps.max_files {
            return Err(errors::invalid_item(format!("{label} holds more than {} files.", caps.max_files)).into());
        }
        if bytes > caps.max_bytes {
            let mb = num::round_i64(caps.max_bytes as f64 / 1024.0 / 1024.0);
            return Err(errors::invalid_item(format!("{label} is larger than {mb} MB.")).into());
        }
    }
    Ok(())
}

/// Directories 0700, files 0600, or 0700 when any execute bit was set. Never follows a symlink (there are none: see
/// [`measure_tree`]).
pub async fn normalize_profile_modes(path: &str) -> rt::Result<()> {
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        let st = fs::lstat(&path).await?;
        if st.is_symbolic_link() {
            continue;
        }
        if st.is_directory() {
            fs::chmod(&path, PROFILE_DIR_MODE).await?;
            let names = fs::readdir(&path).await?;
            pending.extend(names.iter().rev().map(|name| path::join(&[&path, name])));
            continue;
        }
        if st.is_file() {
            fs::chmod(&path, if st.mode & 0o111 == 0 { PROFILE_FILE_MODE } else { PROFILE_DIR_MODE }).await?;
        }
    }
    Ok(())
}

/// One file of a zip: a `/`-separated relative path, its bytes, its unix mode bits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZipEntry {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: i64,
}

/// A `.zip` of `entries` (deflated; stored when that is not smaller), stamped `when` (local time; now when `None`). Regular files
/// only; parents are implied. A `RangeError` past what the format's fields hold (65535 entries, 4 GiB).
pub fn build_zip(entries: &[ZipEntry], when: Option<Date>) -> rt::Result<Vec<u8>> {
    let stamp = dos_date_time(&when.unwrap_or_else(Date::now));
    let mut out: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    for entry in entries {
        let deflated = deflate_raw_sync(&entry.data, ZlibOptions::default())?;
        let ZipEntryRecords { record, central } =
            zip_entry_records(&entry.path, &entry.data, &deflated, out.len() as i64, stamp, entry.mode)?;
        out.extend_from_slice(&record);
        directory.extend_from_slice(&central);
    }
    let count = u16_le(entries.len())?;
    let (directory_size, directory_offset) = (u32_le(directory.len())?, u32_le(out.len())?);
    out.append(&mut directory);
    out.extend(0x0605_4b50_u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend(count);
    out.extend(count);
    out.extend(directory_size);
    out.extend(directory_offset);
    out.extend([0; 2]);
    Ok(out)
}
