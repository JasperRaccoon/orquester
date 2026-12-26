//! Port of apps/daemon/src/mcp/fs-tools.ts
use orq_boxes_1::boxes::contracts::BoxRegistry;
pub use orq_contracts_1::mcp::daemon_api_contract::{ListFilesEntry, ListFilesEntryKind, ListFilesResult, ReadFileWindowOptions, ReadFileWindowResult};
use orq_api_agent_chat_13::api_pkg::agent_chat::utf8_sequence_length;
use orq_boxes_remote_1::boxes::remote::fs::errors::{BoxFsUnavailableError, errno_of};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsLocation, locate_project_fs,
};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::whole_utf8_length;
use rt::fs::{self, Dirent, FileHandle};
use rt::path::{is_absolute, join};
use rt::{Error, ErrorClass, Result, buffer, intl};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

pub const MAX_FS_ENTRIES: usize = 500;
pub const DEFAULT_READ_BYTES: i64 = 64 * 1024;
pub const MAX_READ_BYTES: i64 = 256 * 1024;

/// [`FsTools::read_file_window`] on a directory: `read_file` lists it instead ([`FsTools::list_files`]).
///
/// TS's class extends `ToolError`; a downcast sees only this type, so a reader that asks `is::<ToolError>()` asks for this one too,
/// or uses [`FsDirectoryError::tool_error`]. `err.code()` and `err.message()` are the `ToolError`'s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsDirectoryError;

impl FsDirectoryError {
    /// The `ToolError` it is.
    pub fn tool_error(&self) -> ToolError {
        ToolError::new("INVALID_ARGUMENT", "Path is a directory.")
    }
}

impl ErrorClass for FsDirectoryError {
    fn name(&self) -> Cow<'static, str> {
        "FsDirectoryError".into()
    }
    fn message(&self) -> String {
        self.tool_error().message
    }
    fn code(&self) -> Option<String> {
        Some(self.tool_error().code)
    }
    fn props(&self) -> Map<String, Value> {
        self.tool_error().props()
    }
}

/// `new ToolError("INVALID_ARGUMENT", message)`.
fn invalid(message: &str) -> Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

/// The box error of a box that cannot be used, as the tools answer it.
fn unavailable(error: &Error) -> Option<Error> {
    error.downcast_ref::<BoxFsUnavailableError>().map(|error| ToolError::new(error.code.as_str(), &*error.message).into())
}

/// `error`, a sandbox escape worded without its path.
fn sandboxed(error: Error) -> Error {
    if error.is::<FsSandboxError>() { FsSandboxError::new("Path is not allowed (outside the sandbox).").into() } else { error }
}

/// What a directory that cannot be listed answers.
fn list_refusal(error: &Error) -> Error {
    invalid(match errno_of(error) {
        Some("ENOENT") => "Directory not found.",
        Some("ENOTDIR") => "Path is not a directory.",
        _ => "Unable to list directory.",
    })
}

/// The window asked for: `offset`, and how many bytes at most.
fn window_of(opts: ReadFileWindowOptions) -> (i64, i64) {
    (opts.offset.unwrap_or(0).max(0), opts.max_bytes.unwrap_or(DEFAULT_READ_BYTES).clamp(1, MAX_READ_BYTES))
}

/// How many bytes to read of a file of `size`: the window's, and up to 3 past it, so a window narrower than its first character can
/// still take it whole.
fn read_lengths(size: i64, offset: i64, max_bytes: i64) -> (i64, i64) {
    let read_length = if offset < size { max_bytes.min(size - offset) } else { 0 };
    (read_length, (size.saturating_sub(offset) - read_length).clamp(0, 3))
}

/// [`FsTools::new`]'s options.
#[derive(Clone, Default)]
pub struct FsToolsOptions {
    pub fs_root: String,
    /// Where box projects are, asked at every read (absent: every path is a host path).
    pub boxes: Option<Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>>,
}

/// The two sandboxed file reads behind `DaemonApi`'s `list_directory` and `read_file_range`. A relative path is taken from `fs_root`.
#[derive(Clone)]
pub struct FsTools {
    opts: FsToolsOptions,
}

impl FsTools {
    pub fn new(opts: FsToolsOptions) -> Self {
        Self { opts }
    }

    /// A directory's first [`MAX_FS_ENTRIES`] entries, sorted by name; only files have a size.
    pub async fn list_files(&self, path: &str) -> Result<ListFilesResult> {
        if let Some((fs, safe)) = self.box_path(path).await? {
            return box_list_files(&fs, safe).await;
        }
        let safe = self.resolve_path(path).await?;
        let (mut dirents, truncated) = first_entries(&safe).await.map_err(|error| list_refusal(&error))?;
        dirents.sort_by(|a, b| intl::locale_compare(&a.name, &b.name));
        let entries = dirents.into_iter().map(|entry| {
            let file = join(&[&safe, &entry.name]);
            async move {
                let kind = entry_kind(&entry);
                let size = if kind == ListFilesEntryKind::File { file_size(&file).await } else { 0 };
                ListFilesEntry { name: entry.name, kind, size }
            }
        });
        let entries = rt::promise::all_settled(entries).await;
        Ok(ListFilesResult { path: safe, entries, truncated })
    }

    /// A text file's window, ending on a character boundary; a binary file is refused, a directory is a [`FsDirectoryError`].
    pub async fn read_file_window(&self, path: &str, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
        if let Some((fs, safe)) = self.box_path(path).await? {
            return box_read_file_window(&fs, safe, opts).await;
        }
        let safe = self.resolve_path(path).await?;
        let stat = fs::stat(&safe).await.map_err(|error| {
            invalid(if matches!(error.code(), Some("ENOENT" | "ENOTDIR")) { "File not found." } else { "Unable to read file." })
        })?;
        if stat.is_directory() {
            return Err(FsDirectoryError.into());
        }
        if !stat.is_file() {
            return Err(invalid("Path is not a regular file."));
        }
        let file = fs::open(&safe, "r").await.map_err(|_| invalid("Unable to read file."))?;
        let read = read_window(&file, safe, stat.size, opts).await;
        file.close().await?;
        read
    }

    /// `path` from the sandbox root.
    fn target(&self, path: &str) -> String {
        if is_absolute(path) { path.into() } else { join(&[&self.opts.fs_root, path]) }
    }

    /// The box and the contained host path when `path` is in a box project; `None` for a host path. As the file routes: the project's
    /// folder inside `fs_root` (on the host, its stub), the target inside the folder (in the box).
    async fn box_path(&self, path: &str) -> Result<Option<(BoxProjectFs, String)>> {
        let target = self.target(path);
        let registry = self.opts.boxes.as_ref().and_then(|boxes| boxes());
        let location = locate_project_fs(registry.as_deref(), &target).map_err(|error| unavailable(&error).unwrap_or(error))?;
        let ProjectFsLocation::Box { project_root, fs, .. } = location else { return Ok(None) };
        let contained = async {
            assert_inside_fs_root(&self.opts.fs_root, &project_root).await?;
            fs.assert_inside(&project_root, &target).await
        };
        let safe = contained.await.map_err(|error| unavailable(&error).unwrap_or_else(|| sandboxed(error)))?;
        Ok(Some((fs, safe)))
    }

    async fn resolve_path(&self, path: &str) -> Result<String> {
        assert_inside_fs_root(&self.opts.fs_root, &self.target(path)).await.map_err(sandboxed)
    }
}

/// The directory's first [`MAX_FS_ENTRIES`] entries, as it lists them, and whether there are more.
async fn first_entries(path: &str) -> Result<(Vec<Dirent>, bool)> {
    let mut dir = fs::opendir(path).await?;
    let mut dirents = Vec::new();
    let listed = loop {
        match dir.read().await {
            Ok(Some(_)) if dirents.len() >= MAX_FS_ENTRIES => break Ok(true),
            Ok(Some(entry)) => dirents.push(entry),
            Ok(None) => break Ok(false),
            Err(error) => break Err(error),
        }
    };
    let _ = dir.close().await;
    Ok((dirents, listed?))
}

/// The window of an open text file of `size` bytes.
async fn read_window(file: &FileHandle, safe: String, size: i64, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
    let (offset, max_bytes) = window_of(opts);
    assert_text_file(file, size).await?;
    let (read_length, extra) = read_lengths(size, offset, max_bytes);
    let mut bytes = vec![0; if read_length > 0 { read_length + extra } else { 0 } as usize];
    let bytes_read = if read_length > 0 { file.read(&mut bytes, Some(offset)).await? } else { 0 };
    bytes.truncate(bytes_read);
    Ok(window_result(safe, &bytes, read_length, offset, size))
}

/// The window `bytes` (read from `offset`, `read_length` asked) answers, ending on a character boundary.
fn window_result(safe: String, bytes: &[u8], read_length: i64, offset: i64, size: i64) -> ReadFileWindowResult {
    let window = &bytes[..bytes.len().min(read_length as usize)];
    let mut consumed = window.len();
    if offset + (window.len() as i64) < size {
        // The window ends before the file does: end it on a character boundary, never inside a character. One narrower than the
        // character it starts with takes that character whole (at most 4 bytes), so paging always advances.
        consumed = whole_utf8_length(window);
        if let (0, Some(&lead)) = (consumed, window.first()) {
            consumed = bytes.len().min(utf8_sequence_length(lead));
        }
    }
    ReadFileWindowResult {
        path: safe,
        text: buffer::to_utf8(&bytes[..consumed]),
        size,
        offset,
        truncated: offset + (consumed as i64) < size,
        consumed: consumed as i64,
    }
}

// The two reads for a box project, with the host versions' limits and agent-facing errors.

async fn box_list_files(fs: &BoxProjectFs, safe: String) -> Result<ListFilesResult> {
    let mut listed = fs.readdir(&safe).await.map_err(|error| unavailable(&error).unwrap_or_else(|| list_refusal(&error)))?;
    let truncated = listed.len() > MAX_FS_ENTRIES;
    listed.truncate(MAX_FS_ENTRIES);
    listed.sort_by(|a, b| intl::locale_compare(&a.name, &b.name));
    let entries = listed.into_iter().map(|entry| {
        let kind = box_kind(entry.kind);
        ListFilesEntry { name: entry.name, kind, size: if kind == ListFilesEntryKind::File { entry.size } else { 0 } }
    });
    Ok(ListFilesResult { path: safe, entries: entries.collect(), truncated })
}

const fn box_kind(kind: ProjectFsEntryKind) -> ListFilesEntryKind {
    match kind {
        ProjectFsEntryKind::Dir => ListFilesEntryKind::Dir,
        ProjectFsEntryKind::File => ListFilesEntryKind::File,
        ProjectFsEntryKind::Symlink => ListFilesEntryKind::Symlink,
        ProjectFsEntryKind::Other => ListFilesEntryKind::Other,
    }
}

async fn box_read_file_window(fs: &BoxProjectFs, safe: String, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
    let failed = |error: Error| unavailable(&error).unwrap_or_else(|| invalid("Unable to read file."));
    let stat = fs.stat(&safe, Default::default()).await.map_err(|error| {
        if errno_of(&error) == Some("ENOTDIR") { invalid("File not found.") } else { failed(error) }
    })?;
    let stat = stat.ok_or_else(|| invalid("File not found."))?;
    match stat.kind {
        ProjectFsEntryKind::Dir => return Err(FsDirectoryError.into()),
        ProjectFsEntryKind::File => {}
        _ => return Err(invalid("Path is not a regular file.")),
    }
    let (offset, max_bytes) = window_of(opts);
    let sniff_length = stat.size.min(SNIFF_BYTES);
    if sniff_length > 0 {
        let head = fs.read(&safe, ProjectFsBoundedReadOptions::new(sniff_length)).await.map_err(failed)?;
        if head.contains(&0) {
            return Err(invalid("Refusing to read binary file."));
        }
    }
    let (read_length, extra) = read_lengths(stat.size, offset, max_bytes);
    let bytes = if read_length > 0 {
        let options = ProjectFsBoundedReadOptions { offset: Some(offset), ..ProjectFsBoundedReadOptions::new(read_length + extra) };
        fs.read(&safe, options).await.map_err(failed)?
    } else {
        Default::default()
    };
    Ok(window_result(safe, &bytes, read_length, offset, stat.size))
}

fn entry_kind(entry: &Dirent) -> ListFilesEntryKind {
    if entry.is_directory() {
        ListFilesEntryKind::Dir
    } else if entry.is_file() {
        ListFilesEntryKind::File
    } else if entry.is_symbolic_link() {
        ListFilesEntryKind::Symlink
    } else {
        ListFilesEntryKind::Other
    }
}

async fn file_size(path: &str) -> i64 {
    fs::stat(path).await.map_or(0, |stat| stat.size)
}

/// How much of a file's start tells a binary one.
const SNIFF_BYTES: i64 = 8 * 1024;

async fn assert_text_file(file: &FileHandle, size: i64) -> Result<()> {
    let sniff_length = size.min(SNIFF_BYTES);
    if sniff_length <= 0 {
        return Ok(());
    }
    let mut head = vec![0; sniff_length as usize];
    let bytes_read = file.read(&mut head, Some(0)).await?;
    if head[..bytes_read].contains(&0) { Err(invalid("Refusing to read binary file.")) } else { Ok(()) }
}

#[cfg(test)]
#[path = "fs_tools_test.rs"]
mod fs_tools_test;
