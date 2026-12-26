//! Port of apps/daemon/src/archive.ts: archive content listing for the file browser's preview. A host archive tool (7-Zip
//! preferred, libarchive's bsdtar as a fallback) lists the entries WITHOUT extracting.
//!
//! The tool is spawned with an argument array (no shell) and the caller has already contained the path in the sandbox.
use orq_api_5::api_pkg::{ArchiveEntry, FsArchiveResponse};
use std::cell::RefCell;

/// Max entries returned; protects the client from a pathological archive.
pub const MAX_ENTRIES: usize = 5000;
/// Backstop so an encrypted or corrupt archive that prompts can't hang the daemon.
pub const TOOL_TIMEOUT_MS: i64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolKind {
    SevenZ,
    Bsdtar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tool {
    bin: &'static str,
    kind: ToolKind,
}

thread_local! {
    /// `None`: not looked up yet. `Some(None)`: no tool on PATH.
    static RESOLVED_TOOL: RefCell<Option<Option<Tool>>> = const { RefCell::new(None) };
}

/// Whether an executable `bin` is in one of `process.env.PATH`'s directories.
pub fn on_path(bin: &str) -> bool {
    todo!()
}

/// Parse a `7z l -slt` technical listing (blocks of "Key = Value" lines).
pub fn parse7z(stdout: &str) -> Vec<ArchiveEntry> {
    todo!()
}

/// Parse a `bsdtar -tvf` verbose listing.
pub fn parse_bsdtar(stdout: &str) -> Vec<ArchiveEntry> {
    todo!()
}

/// The entries of the archive at `abs_path`; `supported: false` without a tool or when it can't read the file.
pub async fn list_archive_entries(abs_path: &str) -> FsArchiveResponse {
    todo!()
}
