//! Port of apps/daemon/src/zip.ts: folder to zip for the file browser's download. A host zip tool (libarchive's bsdtar
//! preferred, then Info-ZIP `zip`, then 7-Zip) writes a .zip to STDOUT, with a cwd of the folder's PARENT and the folder's
//! basename as the single entry, so in-zip paths are relative to the folder.
//!
//! SECURITY: every tool stores symlinks as links and never follows them: a link inside the folder could point outside the
//! sandbox, and following it would read those files into the zip.
use rt::process::ChildProcess;
use std::cell::RefCell;

rt::string_enum! {
    /// `ZipTool["kind"]`: whose argument syntax the tool has.
    pub enum ZipToolKind { Bsdtar = "bsdtar", Zip = "zip", SevenZ = "7z" }
}

/// A zip-writing tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipTool {
    pub bin: String,
    pub kind: ZipToolKind,
}

thread_local! {
    /// `None`: not looked up yet. `Some(None)`: no tool on PATH.
    static RESOLVED_ZIP: RefCell<Option<Option<ZipTool>>> = const { RefCell::new(None) };
}

/// First available zip-writing tool on PATH, resolved once and cached (per thread).
pub fn resolve_zip_tool() -> Option<ZipTool> {
    todo!()
}

/// Spawn the resolved tool to write a zip of `abs_dir` to stdout; `None` when no tool is on PATH, `Err` for what `spawn`
/// throws. The caller pipes `child.stdout()` to the response, drains `child.stderr()`, kills the child when the client goes, and
/// destroys the response on the child's `error`.
pub fn spawn_dir_zip(abs_dir: &str) -> rt::Result<Option<ChildProcess>> {
    todo!()
}

/// The argv that writes a zip of `base` (an entry of the cwd) to stdout. Shared with box projects, which run the tool in the
/// box.
pub fn zip_argv(kind: ZipToolKind, base: &str) -> Vec<String> {
    todo!()
}
