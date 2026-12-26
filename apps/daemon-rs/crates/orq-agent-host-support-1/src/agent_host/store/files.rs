//! Port of apps/daemon/src/agent-host/store/files.ts
//!
//! The file primitives the thread store is built on (spec §5.1). Two rules live here:
//! - a whole-file rewrite is **tmp + rename**, so a crash mid-write leaves the previous version intact;
//! - a torn trailing line in an append-only log is **truncated, never fatal**: the process can die between `write()` and
//!   the newline.
use rt::Result;

/// Rewrite a file atomically: write a sibling temp, fsync, rename over. `mode` is `0o600` by default.
pub async fn atomic_write_file(file_path: &str, contents: &str, mode: Option<u32>) -> Result<()> {
    let _ = (file_path, contents, mode);
    todo!()
}

/// Read a UTF-8 file, or `None` when it does not exist.
pub async fn read_file_or_null(file_path: &str) -> Result<Option<String>> {
    let _ = file_path;
    todo!()
}

/// A file's byte length, or 0 when it does not exist.
pub async fn file_size_or_zero(file_path: &str) -> Result<i64> {
    let _ = file_path;
    todo!()
}

/// Split an append-only log into complete, non-empty lines. A trailing fragment with no newline is dropped: a half-written
/// record is not a record.
pub fn split_complete_lines(contents: &str) -> Vec<&str> {
    let _ = contents;
    todo!()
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
    let _ = bytes;
    todo!()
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
    let _ = (file_path, start, end);
    todo!()
}

/// Cut a torn trailing fragment off an append-only log, in place: a file that does not end with a newline is truncated to
/// the byte after its last one, or to empty when it has none. Only a fragment is ever cut: a complete line ends with its
/// newline, whether or not it decodes. Answers the file's size afterwards (0 when it does not exist).
pub async fn truncate_torn_tail(file_path: &str) -> Result<i64> {
    let _ = file_path;
    todo!()
}

/// Read the last complete line of a file without reading the whole thing. `None` for an empty file, a file of one torn
/// line, or a read error.
pub async fn read_last_complete_line(file_path: &str) -> Option<String> {
    let _ = file_path;
    todo!()
}
