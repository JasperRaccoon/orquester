//! Port of apps/daemon/src/knowledge/store/fs.ts
use rt::Result;

/// Temp files are hidden and end in `.tmp`, so neither the store nor myKG (`*.md`) ever reads one.
pub const TMP_SUFFIX: &str = ".tmp";

/// Write `content` to a hidden temp file beside `path`, then rename it over `path`. Mode 0600.
pub async fn write_file_atomic(path: &str, content: impl AsRef<[u8]>) -> Result<()> {
    write_file_atomic_mode(path, content, 0o600).await
}

/// [`write_file_atomic`] with TS's third argument, the file's `mode`.
pub async fn write_file_atomic_mode(path: &str, content: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    todo!()
}

/// The file's text, or `None` when it does not exist.
pub async fn read_text_or_null(path: &str) -> Result<Option<String>> {
    todo!()
}

/// Removes the file; one that is not there is fine.
pub async fn remove_if_exists(path: &str) -> Result<()> {
    todo!()
}

/// Whether `name` is one of [`write_file_atomic`]'s temp files.
pub fn is_temp_name(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(TMP_SUFFIX)
}
