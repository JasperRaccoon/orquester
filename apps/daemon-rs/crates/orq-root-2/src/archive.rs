//! Port of apps/daemon/src/archive.ts: archive content listing for the file browser's preview. A host archive tool (7-Zip
//! preferred, libarchive's bsdtar as a fallback) lists the entries WITHOUT extracting.
//!
//! The tool is spawned with an argument array (no shell) and the caller has already contained the path in the sandbox.
use orq_api_5::api_pkg::{ArchiveEntry, FsArchiveResponse};
use rt::fs::{constants, sync};
use rt::num;
use rt::process::{ExecFileOptions, exec_file};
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
    let path = rt::env::get("PATH").unwrap_or_default();
    path.split(rt::path::DELIMITER).filter(|dir| !dir.is_empty()).any(|dir| sync::access(&format!("{dir}/{bin}"), constants::X_OK).is_ok())
}

/// First available archive tool on PATH, resolved once and cached.
fn resolve_tool() -> Option<Tool> {
    if let Some(resolved) = RESOLVED_TOOL.with_borrow(|tool| *tool) {
        return resolved;
    }
    let seven_z = ["7z", "7zz", "7za"].into_iter().find(|bin| on_path(bin)).map(|bin| Tool { bin, kind: ToolKind::SevenZ });
    let tool = seven_z.or_else(|| on_path("bsdtar").then_some(Tool { bin: "bsdtar", kind: ToolKind::Bsdtar }));
    RESOLVED_TOOL.set(Some(tool));
    tool
}

/// Parse a `7z l -slt` technical listing (blocks of "Key = Value" lines).
pub fn parse7z(stdout: &str) -> Vec<ArchiveEntry> {
    let mut entries = Vec::new();
    for block in rt::re!(r"\r?\n\r?\n").split(stdout) {
        let field = |re: &rt::Regex| re.exec(block).and_then(|m| m.get(1));
        let Some(path) = field(rt::re!(r"^Path = (.+)$", "m")) else { continue };
        // The header block before the file list has "Path = <the archive itself>" and none of the file fields.
        let size = field(rt::re!(r"^Size = (\d+)$", "m"));
        let attr = field(rt::re!(r"^Attributes = (.+)$", "m"));
        let folder = field(rt::re!(r"^Folder = (.+)$", "m"));
        if size.is_none() && attr.is_none() && folder.is_none() {
            continue;
        }
        let dir = attr.is_some_and(|a| a.contains('D')) || folder == Some("+");
        entries.push(ArchiveEntry { name: path.to_owned(), size: size.map_or(0, |s| num::number(s) as i64), dir });
    }
    entries
}

/// Parse a `bsdtar -tvf` verbose listing.
pub fn parse_bsdtar(stdout: &str) -> Vec<ArchiveEntry> {
    let mut entries = Vec::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        // e.g. "drwxr-xr-x  0 user group   0 Jun 24 12:00 dir/name/"
        let Some(m) = rt::re!(r"^([\w-]{10})\s+\S+\s+\S+\s+\S+\s+(\d+)\s+\S+\s+\S+\s+\S+\s+(.+)$").exec(line) else { continue };
        let (perms, size, name) = (m.str(1), m.str(2), m.str(3));
        entries.push(ArchiveEntry { name: name.to_owned(), size: num::number(size) as i64, dir: perms.starts_with('d') || name.ends_with('/') });
    }
    entries
}

/// The entries of the archive at `abs_path`; `supported: false` without a tool or when it can't read the file.
pub async fn list_archive_entries(abs_path: &str) -> FsArchiveResponse {
    let Some(tool) = resolve_tool() else {
        return FsArchiveResponse { reason: Some("No archive tool (7z/bsdtar) on PATH.".into()), ..Default::default() };
    };
    let options = ExecFileOptions { max_buffer: Some(32 * 1024 * 1024), timeout: TOOL_TIMEOUT_MS, ..Default::default() };
    let listed = match tool.kind {
        // -slt: technical listing; -p: empty password (don't prompt); --: end switches.
        ToolKind::SevenZ => exec_file(tool.bin, &["l", "-slt", "-p", "--", abs_path], options).await.map(|out| parse7z(&out.stdout)),
        ToolKind::Bsdtar => exec_file(tool.bin, &["-tvf", abs_path], options).await.map(|out| parse_bsdtar(&out.stdout)),
    };
    match listed {
        Ok(mut entries) => {
            let truncated = entries.len() > MAX_ENTRIES;
            entries.truncate(MAX_ENTRIES);
            FsArchiveResponse { supported: true, entries, truncated, tool: Some(tool.bin.into()), reason: None }
        }
        // The tool ran but couldn't read it (encrypted, corrupt, unknown format, timeout).
        Err(error) => FsArchiveResponse {
            tool: Some(tool.bin.into()),
            reason: Some(error.message().split('\n').next().unwrap_or_default().to_owned()),
            ..Default::default()
        },
    }
}
