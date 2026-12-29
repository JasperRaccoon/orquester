//! Port of apps/daemon/src/knowledge/store/fs.ts
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions, mkdir, read_file_to_string, rename, rm, write_file_with};
use rt::json::{self, Value};
use rt::path::{basename, dirname, join};
use rt::{Result, crypto, num};

/// Temp files are hidden and end in `.tmp`, so neither the store nor myKG (`*.md`) ever reads one.
pub const TMP_SUFFIX: &str = ".tmp";

/// Write `content` to a hidden temp file beside `path`, then rename it over `path`. Mode 0600.
pub async fn write_file_atomic(path: &str, content: impl AsRef<[u8]>) -> Result<()> {
    write_file_atomic_mode(path, content, 0o600).await
}

/// [`write_file_atomic`] with TS's third argument, the file's `mode`.
pub async fn write_file_atomic_mode(path: &str, content: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    let dir = dirname(path);
    mkdir(&dir, MkdirOptions::RECURSIVE).await?;
    let tmp = join(&[&dir, &format!(".{}.{}{TMP_SUFFIX}", basename(path), crypto::random_hex(6))]);
    let written = async {
        write_file_with(&tmp, content, WriteFileOptions::new().mode(mode.into())).await?;
        rename(&tmp, path).await
    };
    if let Err(error) = written.await {
        let _ = rm(&tmp, RmOptions::FORCE).await;
        return Err(error);
    }
    Ok(())
}

/// The file's text, or `None` when it does not exist.
pub async fn read_text_or_null(path: &str) -> Result<Option<String>> {
    match read_file_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(error) => Err(error),
    }
}

/// The JSON file of a small record store as `read` takes it (`read(&Value::Null)`: an empty one, when there is no file). One that does not parse is moved
/// aside and the store starts empty; one that is there but cannot be read gives an empty store that `set_read_only` marks, so nothing is written over it.
/// Never fails.
pub async fn load_store_file<T>(path: &str, read: fn(&Value) -> T, set_read_only: impl FnOnce(&mut T), now: Date, logger: &dyn KnowledgeLogger) -> T {
    match read_text_or_null(path).await {
        Ok(None) => read(&Value::Null),
        Ok(Some(text)) => match json::parse(&text) {
            Ok(value) => read(&value),
            Err(_) => {
                let aside = format!("{path}.unreadable-{}", num::to_string(now.get_time()));
                let _ = rename(path, &aside).await;
                logger.warn(&format!("knowledge: {} did not read; moved to {aside}", basename(path)));
                read(&Value::Null)
            }
        },
        Err(error) => {
            logger.warn(&format!("knowledge: {} could not be read, so nothing is written to it ({})", basename(path), error.message()));
            let mut file = read(&Value::Null);
            set_read_only(&mut file);
            file
        }
    }
}

/// Removes the file; one that is not there is fine.
pub async fn remove_if_exists(path: &str) -> Result<()> {
    rm(path, RmOptions::FORCE).await
}

/// Whether `name` is one of [`write_file_atomic`]'s temp files.
pub fn is_temp_name(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(TMP_SUFFIX)
}
