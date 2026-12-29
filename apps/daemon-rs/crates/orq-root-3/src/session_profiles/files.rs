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
use rt::date::Date;
use rt::zlib::{ZlibOptions, crc32, deflate_raw_sync};
use rt::{Error, fs, num, path, sort};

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

/// MS-DOS time and date of `when` (local time, 2-second resolution; 1980 at the earliest).
fn dos_date_time(when: &Date) -> (u16, u16) {
    let year = when.get_full_year().max(1980);
    let time = (when.get_hours() << 11) | (when.get_minutes() << 5) | (when.get_seconds() / 2);
    let date = ((year - 1980) << 9) | ((when.get_month() + 1) << 5) | when.get_date();
    (time as u16, date as u16)
}

fn out_of_range(value: usize, max: u32) -> Error {
    let message = format!("The value of \"value\" is out of range. It must be >= 0 and <= {max}. Received {value}");
    Error::node("RangeError", "ERR_OUT_OF_RANGE", message)
}
fn u16_le(value: usize) -> rt::Result<[u8; 2]> {
    u16::try_from(value).map(u16::to_le_bytes).map_err(|_| out_of_range(value, u16::MAX.into()))
}
fn u32_le(value: usize) -> rt::Result<[u8; 4]> {
    u32::try_from(value).map(u32::to_le_bytes).map_err(|_| out_of_range(value, u32::MAX))
}

/// A `.zip` of `entries` (deflated; stored when that is not smaller), stamped `when` (local time; now when `None`). Regular files
/// only; parents are implied. A `RangeError` past what the format's fields hold (65535 entries, 4 GiB).
pub fn build_zip(entries: &[ZipEntry], when: Option<Date>) -> rt::Result<Vec<u8>> {
    let (time, date) = dos_date_time(&when.unwrap_or_else(Date::now));
    let (time, date) = (time.to_le_bytes(), date.to_le_bytes());
    let mut out: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    for entry in entries {
        let offset = u32_le(out.len())?;
        let name = entry.path.as_bytes();
        let crc = crc32(&entry.data).to_le_bytes();
        let deflated = deflate_raw_sync(&entry.data, ZlibOptions::default())?;
        let stored = deflated.len() >= entry.data.len();
        let body = if stored { &entry.data } else { &deflated };
        let method: [u8; 2] = if stored { [0, 0] } else { [8, 0] };
        let (packed, size, name_length) = (u32_le(body.len())?, u32_le(entry.data.len())?, u16_le(name.len())?);
        // UTF-8 names.
        let flags = 0x0800_u16.to_le_bytes();
        let version = 20_u16.to_le_bytes();

        out.extend(0x0403_4b50_u32.to_le_bytes());
        for field in [version, flags, method, time, date] {
            out.extend(field);
        }
        for field in [crc, packed, size] {
            out.extend(field);
        }
        out.extend(name_length);
        out.extend([0; 2]);
        out.extend_from_slice(name);
        out.extend_from_slice(body);

        directory.extend(0x0201_4b50_u32.to_le_bytes());
        // Made by unix.
        let made_by = ((3_u16 << 8) | 20).to_le_bytes();
        for field in [made_by, version, flags, method, time, date] {
            directory.extend(field);
        }
        for field in [crc, packed, size] {
            directory.extend(field);
        }
        directory.extend(name_length);
        // No extra field, comment, disk number or internal attributes.
        directory.extend([0; 8]);
        // A regular file.
        directory.extend((((0o100_000 | (entry.mode & 0o777)) as u32) << 16).to_le_bytes());
        directory.extend(offset);
        directory.extend_from_slice(name);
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
