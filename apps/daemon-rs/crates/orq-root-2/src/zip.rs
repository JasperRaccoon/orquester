//! Port of apps/daemon/src/zip.ts: folder to zip for the file browser's download. A host zip tool (libarchive's bsdtar
//! preferred, then Info-ZIP `zip`, then 7-Zip) writes a .zip to STDOUT, with a cwd of the folder's PARENT and the folder's
//! basename as the single entry, so in-zip paths are relative to the folder.
//!
//! SECURITY: every tool stores symlinks as links and never follows them: a link inside the folder could point outside the
//! sandbox, and following it would read those files into the zip.
use crate::archive::on_path;
use rt::path;
use rt::process::{ChildProcess, SpawnOptions, spawn};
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
    if let Some(resolved) = RESOLVED_ZIP.with_borrow(Clone::clone) {
        return resolved;
    }
    // bsdtar stores symlinks by default and reliably writes a zip to stdout.
    let order = [
        ("bsdtar", ZipToolKind::Bsdtar),
        ("zip", ZipToolKind::Zip),
        ("7z", ZipToolKind::SevenZ),
        ("7zz", ZipToolKind::SevenZ),
        ("7za", ZipToolKind::SevenZ),
    ];
    let tool = order.into_iter().find(|(bin, _)| on_path(bin)).map(|(bin, kind)| ZipTool { bin: bin.into(), kind });
    RESOLVED_ZIP.set(Some(tool.clone()));
    tool
}

/// Spawn the resolved tool to write a zip of `abs_dir` to stdout; `None` when no tool is on PATH, `Err` for what `spawn`
/// throws. The caller pipes `child.stdout()` to the response, drains `child.stderr()`, kills the child when the client goes, and
/// destroys the response on the child's `error`.
pub fn spawn_dir_zip(abs_dir: &str) -> rt::Result<Option<ChildProcess>> {
    let Some(tool) = resolve_zip_tool() else { return Ok(None) };
    let options = SpawnOptions { cwd: Some(path::dirname(abs_dir)), ..Default::default() };
    spawn(&tool.bin, &zip_argv(tool.kind, &path::basename(abs_dir)), options).map(Some)
}

/// The argv that writes a zip of `base` (an entry of the cwd) to stdout. Shared with box projects, which run the tool in the
/// box.
pub fn zip_argv(kind: ZipToolKind, base: &str) -> Vec<String> {
    let dotted = format!("./{base}");
    let args: &[&str] = match kind {
        // -f - : write to stdout. bsdtar reads a bare `-name` as options (`-T` opens a list of files) and `@name` as an archive to
        // append, even after `--`: the entry goes in as `./name`, less its first component in the zip. Not -s: a bsdtar
        // built without regex support, as on Windows, refuses it.
        ZipToolKind::Bsdtar => &["-c", "--format", "zip", "-f", "-", "--strip-components", "1", &dotted],
        // -y store symlinks; "-" archive == stdout; -- ends switches
        ZipToolKind::Zip => &["-r", "-y", "-q", "-", "--", base],
        // -so writes to stdout, but the parser still takes the first non-switch token as the (ignored) archive name: without a
        // dummy one 7z archives the whole cwd (the folder's parent) and leaks sibling files. -snl stores symlinks; -spd
        // takes `*` and `?` in the name literally, which would pack matching siblings.
        ZipToolKind::SevenZ => &["a", "-tzip", "-snl", "-spd", "-so", "dummy.zip", "--", base],
    };
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

#[cfg(test)]
#[path = "zip_test.rs"]
mod zip_test;
