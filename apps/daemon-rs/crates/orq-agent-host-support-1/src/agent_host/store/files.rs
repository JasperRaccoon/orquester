//! Port of apps/daemon/src/agent-host/store/files.ts
//!
//! The file primitives the thread store is built on. Two rules live here:
//! - a whole-file rewrite is **tmp + rename**, so a crash mid-write leaves the previous version intact;
//! - a torn trailing line in an append-only log is **truncated, never fatal**: the process can die between `write()` and
//!   the newline.
use rt::fs::{self, FileHandle, MkdirOptions, RmOptions};
use rt::{Result, buffer, path};

const WINDOW_BYTES: i64 = 64 * 1024;

/// Rewrite a file atomically, creating its directory first. `mode` is `0o600` by default.
pub async fn atomic_write_file(file_path: &str, contents: &str, mode: Option<u32>) -> Result<()> {
    fs::mkdir(&path::dirname(file_path), MkdirOptions::RECURSIVE).await?;
    replace_file(file_path, contents, mode).await
}

/// Rewrite a file atomically in a directory that exists: write a sibling temp, fsync, rename over. Whatever fails, the temp
/// is removed. `mode` is `0o600` by default.
pub async fn replace_file(file_path: &str, contents: &str, mode: Option<u32>) -> Result<()> {
    // `pid + Date.now()` collides for two writes in the same millisecond: the second `rename` then fails with ENOENT.
    let name = format!(".{}.{}.{}.tmp", path::basename(file_path), rt::process::pid(), rt::crypto::random_uuid());
    let tmp = path::join(&[&path::dirname(file_path), &name]);
    let handle = fs::open_with_mode(&tmp, "w", i64::from(mode.unwrap_or(0o600))).await?;
    let replaced = async {
        let written = async {
            handle.write_file(contents).await?;
            handle.sync().await
        }
        .await;
        handle.close().await?;
        written?;
        fs::rename(&tmp, file_path).await
    }
    .await;
    if replaced.is_err() {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
    }
    replaced
}

/// Read a UTF-8 file, or `None` when it does not exist.
pub async fn read_file_or_null(file_path: &str) -> Result<Option<String>> {
    absent_as_none(fs::read_file_to_string(file_path).await)
}

/// A file's byte length, or 0 when it does not exist.
pub async fn file_size_or_zero(file_path: &str) -> Result<i64> {
    Ok(absent_as_none(fs::stat(file_path).await)?.map_or(0, |stat| stat.size))
}

fn absent_as_none<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(error) => Err(error),
    }
}

/// Split an append-only log into complete, non-empty lines. A trailing fragment with no newline is dropped: a half-written
/// record is not a record.
pub fn split_complete_lines(contents: &str) -> Vec<&str> {
    let Some(last) = contents.rfind('\n') else { return Vec::new() };
    contents[..last].split('\n').filter(|line| !line.is_empty()).collect()
}

/// One complete line of a byte window: `[start, newline)`, relative to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSpan {
    pub start: usize,
    /// Index of the line's newline byte: its exclusive text end.
    pub newline: usize,
}

/// What [`split_complete_line_spans`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompleteLineSpans {
    pub spans: Vec<LineSpan>,
    /// The window ends in a fragment with no newline.
    pub torn: bool,
}

/// [`split_complete_lines`] by BYTE offset, for readers that report where each line sits. Same rules: empty lines are
/// skipped, and a trailing fragment is dropped and reported as torn.
pub fn split_complete_line_spans(bytes: &[u8]) -> CompleteLineSpans {
    let mut spans = Vec::new();
    let mut start = 0;
    while let Some(newline) = buffer::index_of(bytes, b"\n", start) {
        if newline > start {
            spans.push(LineSpan { start, newline });
        }
        start = newline + 1;
    }
    CompleteLineSpans { spans, torn: start < bytes.len() }
}

/// What [`read_file_window`] read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileWindow {
    pub bytes: Vec<u8>,
    /// The whole file's size.
    pub size: i64,
}

/// Read the bytes of `[start, end)` (`end` defaults to, and is clamped at, the end of the file) and the file's size.
/// `None` when the file does not exist.
pub async fn read_file_window(file_path: &str, start: i64, end: Option<i64>) -> Result<Option<FileWindow>> {
    let Some(handle) = absent_as_none(fs::open(file_path, "r").await)? else { return Ok(None) };
    let window = async {
        let size = handle.stat().await?.size;
        let length = (end.unwrap_or(size).min(size) - start).max(0);
        Ok(FileWindow { bytes: read_from(&handle, length, start).await?, size })
    }
    .await;
    handle.close().await?;
    window.map(Some)
}

/// The `length` bytes from `position`, fewer where the file ends: `read` may answer short, only an empty one means the end.
async fn read_from(handle: &FileHandle, length: i64, position: i64) -> Result<Vec<u8>> {
    let length = usize::try_from(length).unwrap_or(0);
    let mut bytes = Vec::new();
    while bytes.len() < length {
        let read = handle.read_up_to(length - bytes.len(), Some(position + bytes.len() as i64)).await?;
        if read.is_empty() {
            break;
        }
        if bytes.is_empty() {
            bytes = read;
        } else {
            bytes.extend_from_slice(&read);
        }
    }
    Ok(bytes)
}

/// Cut a torn trailing fragment off an append-only log, in place: a file that does not end with a newline is truncated to
/// the byte after its last one, or to empty when it has none. Only a fragment is ever cut: a complete line ends with its
/// newline, whether or not it decodes. Answers the file's size afterwards (0 when it does not exist).
pub async fn truncate_torn_tail(file_path: &str) -> Result<i64> {
    let Some(handle) = absent_as_none(fs::open(file_path, "r").await)? else { return Ok(0) };
    let tail = find_tail(&handle).await;
    handle.close().await?;
    match tail? {
        Tail::Whole { size } => Ok(size),
        Tail::Torn { complete } => {
            fs::truncate(file_path, complete).await?;
            Ok(complete)
        }
    }
}

enum Tail {
    /// The file is empty or ends with a newline.
    Whole { size: i64 },
    /// It ends with a fragment; its complete lines take this many bytes.
    Torn { complete: i64 },
}

async fn find_tail(handle: &FileHandle) -> Result<Tail> {
    let size = handle.stat().await?.size;
    if size == 0 || read_from(handle, 1, size - 1).await? == b"\n" {
        return Ok(Tail::Whole { size });
    }
    // Walk back a window at a time to the last newline; the final byte is already known not to be one.
    let mut end = size - 1;
    while end > 0 {
        let start = (end - WINDOW_BYTES).max(0);
        let window = read_from(handle, end - start, start).await?;
        if let Some(newline) = buffer::last_index_of(&window, b"\n") {
            return Ok(Tail::Torn { complete: start + newline as i64 + 1 });
        }
        end = start;
    }
    Ok(Tail::Torn { complete: 0 })
}

/// Read the last complete line of a file without reading the whole thing. `None` for an empty file, a file of one torn
/// line, or a read error.
pub async fn read_last_complete_line(file_path: &str) -> Option<String> {
    let handle = fs::open(file_path, "r").await.ok()?;
    let line = last_complete_line(&handle).await;
    let _ = handle.close().await;
    line.ok().flatten()
}

async fn last_complete_line(handle: &FileHandle) -> Result<Option<String>> {
    let size = handle.stat().await?.size;
    if size == 0 {
        return Ok(None);
    }
    // Walk backwards, a wider window at a time, until a complete line is in hand.
    for attempt in 1..=8 {
        let start = (size - WINDOW_BYTES * attempt).max(0);
        let text = buffer::into_utf8(handle.read_up_to((size - start) as usize, Some(start)).await?);
        let lines = split_complete_lines(&text);
        // With start > 0 the window's first line may itself be a fragment, but its LAST complete line is whole when there is
        // another before it: it is terminated inside the window.
        if start == 0 || lines.len() > 1 {
            return Ok(lines.last().map(|line| (*line).to_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "files_test.rs"]
mod files_test;
