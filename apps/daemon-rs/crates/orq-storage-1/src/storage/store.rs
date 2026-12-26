//! Port of apps/daemon/src/storage/store.ts
//!
//! One file per volume in `storage_scans_dir(appdir)`: `scan-<encoded mount point>.json`, rewritten whole (temp + fsync + rename) after
//! each scan or action, so a full disk or a crash leaves the previous scan. Nodes are packed as arrays to keep a few hundred thousand of
//! them in a small file:
//!
//! ```text
//! file → [name, size, apparent]
//! dir  → [name, size, apparent, items, flags, [children…], smaller?]
//!        flags: 1 = unreadable; smaller = [size, apparent, items]
//! ```
//!
//! Anything that does not validate (another format, a newer version, a torn file) loads as "no scan".
use super::tree::SavedScan;
use indexmap::IndexMap;
use rt::{LocalBoxFuture, Result};

const FORMAT: &str = "orquester.storage-scan";
const VERSION: i64 = 1;
const PREFIX: &str = "scan-";
const SUFFIX: &str = ".json";
/// gdu's export while a scan runs.
pub const EXPORT_SUFFIX: &str = ".export.json";
/// The running gdu's process group while a scan runs (`gdu::kill_leftover_scan`).
pub const SCAN_PID_FILE: &str = "gdu.pid";

/// The file name of `volume`'s saved scan.
pub fn scan_file_name(volume: &str) -> String {
    todo!()
}

/// Parse a saved scan file's text; `None` for anything not a valid current-format scan.
pub fn decode_saved_scan(text: &str) -> Option<SavedScan> {
    todo!()
}

/// A saved scan file's text.
pub fn encode_saved_scan(scan: &SavedScan) -> String {
    todo!()
}

/// Writes `scan` in `dir`. The scan is encoded now; the future owns the text, so no borrow of the scan is held across its await.
pub fn write_saved_scan(dir: &str, scan: &SavedScan) -> LocalBoxFuture<'static, Result<()>> {
    todo!()
}

/// Every readable saved scan in `dir`, keyed by volume. Removes what a previous daemon left behind mid-write: gdu exports and atomic-write
/// temp files.
pub async fn load_saved_scans(dir: &str) -> IndexMap<String, SavedScan> {
    todo!()
}
