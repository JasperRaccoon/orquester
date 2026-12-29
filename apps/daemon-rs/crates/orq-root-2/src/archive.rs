//! Port of apps/daemon/src/archive.ts: archive content listing for the file browser's preview. A host archive tool (7-Zip,
//! libarchive's bsdtar or GNU tar, see [`pick_archive_tool`]) lists the entries WITHOUT extracting.
//!
//! The tool is spawned with an argument array (no shell) and the caller has already contained the path in the sandbox.
use orq_api_5::api_pkg::{ArchiveEntry, FsArchiveResponse};
use rt::fs::{constants, sync};
use rt::num;
use rt::process::{ExecFileOptions, exec_file};
use std::cell::Cell;

/// Max entries returned; protects the client from a pathological archive.
pub const MAX_ENTRIES: usize = 5000;
/// Backstop so an encrypted or corrupt archive that prompts can't hang the daemon.
pub const TOOL_TIMEOUT_MS: i64 = 15_000;

rt::string_enum! {
    /// An archive tool's arguments and output format. `Tar`: GNU tar.
    pub enum ArchiveToolKind { SevenZ = "7z", Bsdtar = "bsdtar", Tar = "tar" }
}

/// An archive tool that can list entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveTool {
    pub bin: String,
    pub kind: ArchiveToolKind,
}

/// The listing tools a host or box has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArchiveTools<'a> {
    /// `7z`, `7zz` or `7za`.
    pub seven_zip: Option<&'a str>,
    pub bsdtar: Option<&'a str>,
    /// GNU tar, as `tar`.
    pub gnu_tar: bool,
}

thread_local! {
    /// `None`: not looked up yet.
    static RESOLVED_TOOLS: Cell<Option<ArchiveTools<'static>>> = const { Cell::new(None) };
}

/// Whether an executable `bin` is in one of `process.env.PATH`'s directories.
pub fn on_path(bin: &str) -> bool {
    let path = rt::env::get("PATH").unwrap_or_default();
    path.split(rt::path::DELIMITER).filter(|dir| !dir.is_empty()).any(|dir| sync::access(&format!("{dir}/{bin}"), constants::X_OK).is_ok())
}

/// The host's archive tools, looked up on PATH once and cached.
fn host_tools() -> ArchiveTools<'static> {
    RESOLVED_TOOLS.get().unwrap_or_else(|| {
        let tools = ArchiveTools {
            seven_zip: ["7z", "7zz", "7za"].into_iter().find(|bin| on_path(bin)),
            bsdtar: on_path("bsdtar").then_some("bsdtar"),
            gnu_tar: cfg!(target_os = "linux") && on_path("tar"),
        };
        RESOLVED_TOOLS.set(Some(tools));
        tools
    })
}

/// The tool that lists the archive at `path`: 7-Zip, then bsdtar. 7-Zip sees only the inner `.tar` of a compressed tar, so there it comes
/// last, after bsdtar and GNU tar.
pub fn pick_archive_tool(path: &str, tools: ArchiveTools) -> Option<ArchiveTool> {
    let tool = |bin: &str, kind| ArchiveTool { bin: bin.to_owned(), kind };
    let seven_zip = tools.seven_zip.map(|bin| tool(bin, ArchiveToolKind::SevenZ));
    let bsdtar = tools.bsdtar.map(|bin| tool(bin, ArchiveToolKind::Bsdtar));
    if rt::re!(r"\.(?:tgz|tar\.(?:gz|bz2|xz))$", "i").test(path) {
        return bsdtar.or_else(|| tools.gnu_tar.then(|| tool("tar", ArchiveToolKind::Tar))).or(seven_zip);
    }
    seven_zip.or(bsdtar)
}

/// The arguments that make a tool of `kind` list the archive at `path`.
pub fn archive_list_args(kind: ArchiveToolKind, path: &str) -> Vec<&str> {
    match kind {
        // -slt: technical listing; -p: empty password (don't prompt); --: end switches.
        ArchiveToolKind::SevenZ => vec!["l", "-slt", "-p", "--", path],
        ArchiveToolKind::Bsdtar => vec!["-tvf", path],
        ArchiveToolKind::Tar => vec!["--quoting-style=literal", "-tvf", path],
    }
}

/// The variables that give the tool a UTF-8 locale: without one bsdtar fails on an archive with non-ASCII UTF-8 names.
pub fn archive_list_env(macos: bool) -> [(String, String); 2] {
    // (LC_ALL, when set, would win over LC_CTYPE.)
    [("LC_ALL".into(), String::new()), ("LC_CTYPE".into(), if macos { "en_US.UTF-8" } else { "C.UTF-8" }.into())]
}

/// The entries in what a tool of `kind` printed for [`archive_list_args`].
pub fn parse_archive_listing(kind: ArchiveToolKind, stdout: &str) -> Vec<ArchiveEntry> {
    match kind {
        ArchiveToolKind::SevenZ => parse7z(stdout),
        // e.g. "drwxr-xr-x  0 user group   0 Jun 24 12:00 dir/name/"
        ArchiveToolKind::Bsdtar => {
            let mut entries = parse_tar_listing(stdout, rt::re!(r"^([\w-]{10})\s+\S+\s+\S+\s+\S+\s+(\d+)\s+\S+\s+\S+\s+\S+\s+(.+)$"));
            for entry in &mut entries {
                entry.name = unescape_bsdtar(&entry.name);
            }
            entries
        }
        // e.g. "drwxr-xr-x user/group   0 2026-06-24 12:00 dir/name/"
        ArchiveToolKind::Tar => parse_tar_listing(stdout, rt::re!(r"^([\w-]{10})\s+\S+\s+(\d+)\s+\S+\s+\S+\s+(.+)$")),
    }
}

/// Parse a `7z l -slt` technical listing (blocks of "Key = Value" lines).
fn parse7z(stdout: &str) -> Vec<ArchiveEntry> {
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

/// Parse a verbose tar listing whose lines match `format` (permissions, size, name).
fn parse_tar_listing(stdout: &str, format: &rt::Regex) -> Vec<ArchiveEntry> {
    let mut entries = Vec::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        let Some(m) = format.exec(line) else { continue };
        let (perms, size, name) = (m.str(1), m.str(2), m.str(3));
        entries.push(ArchiveEntry { name: name.to_owned(), size: num::number(size) as i64, dir: perms.starts_with('d') || name.ends_with('/') });
    }
    entries
}

/// A name as stored: bsdtar prints backslashes, and the bytes its locale cannot print, as C escapes (`\303\251` for é).
fn unescape_bsdtar(name: &str) -> String {
    let mut rest = name.as_bytes();
    let mut bytes = Vec::with_capacity(rest.len());
    while let [first, tail @ ..] = rest {
        let (byte, left) = match (first, tail) {
            (b'\\', [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', left @ ..]) => (((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0'), left),
            (b'\\', [b'a', left @ ..]) => (7, left),
            (b'\\', [b'b', left @ ..]) => (8, left),
            (b'\\', [b't', left @ ..]) => (b'\t', left),
            (b'\\', [b'n', left @ ..]) => (b'\n', left),
            (b'\\', [b'v', left @ ..]) => (11, left),
            (b'\\', [b'f', left @ ..]) => (12, left),
            (b'\\', [b'r', left @ ..]) => (b'\r', left),
            (b'\\', [b'\\', left @ ..]) => (b'\\', left),
            (byte, left) => (*byte, left),
        };
        bytes.push(byte);
        rest = left;
    }
    rt::buffer::to_utf8(&bytes)
}

/// The entries of the archive at `abs_path`; `supported: false` without a tool or when it can't read the file.
pub async fn list_archive_entries(abs_path: &str) -> FsArchiveResponse {
    let Some(ArchiveTool { bin, kind }) = pick_archive_tool(abs_path, host_tools()) else {
        return FsArchiveResponse { reason: Some("No archive tool (7z/bsdtar) on PATH.".into()), ..Default::default() };
    };
    let mut env = rt::env::all();
    env.extend(archive_list_env(cfg!(target_os = "macos")));
    let options = ExecFileOptions { env: Some(env), max_buffer: Some(32 * 1024 * 1024), timeout: TOOL_TIMEOUT_MS, ..Default::default() };
    let listed = exec_file(&bin, &archive_list_args(kind, abs_path), options).await.map(|out| parse_archive_listing(kind, &out.stdout));
    match listed {
        Ok(mut entries) => {
            let truncated = entries.len() > MAX_ENTRIES;
            entries.truncate(MAX_ENTRIES);
            FsArchiveResponse { supported: true, entries, truncated, tool: Some(bin), reason: None }
        }
        // The tool ran but couldn't read it (encrypted, corrupt, unknown format, timeout).
        Err(error) => FsArchiveResponse {
            tool: Some(bin),
            reason: Some(error.message().split('\n').next().unwrap_or_default().to_owned()),
            ..Default::default()
        },
    }
}

#[cfg(test)]
#[path = "archive_test.rs"]
mod archive_test;
