//! Port of apps/daemon/src/agent-host/index/sqlite.ts
//!
//! Agent host: the thread index's SQLite driver and file lifecycle (design 2026-09-23 "thread index and lazy boot", §C, invariants 1, 5
//! and 8).
//!
//! TS resolves better-sqlite3 once, when the module loads, and runs without an index when its native binding cannot load. Here SQLite is
//! linked in, so [`DEFAULT_SQLITE_DRIVER`] is always there.
//!
//! The file is a cache (invariant 1): whatever is wrong with it (another schema version, a failed `quick_check`, not a database at all) is
//! fixed by deleting it (plus `-wal`/`-shm`) and starting empty; the boot catch-up then re-derives every thread from its log. It holds the
//! full text of every conversation, so it is created 0600 and chmodded 0600 on every open (invariant 8). SQLite gives the `-wal`/`-shm`
//! siblings the main file's mode.
use super::schema::{INDEX_SCHEMA_VERSION, INDEX_TABLES, SCHEMA_STATEMENTS, SCHEMA_VERSION_KEY};
use ::sqlite::Value as SqlValue;
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use rt::fs::{MkdirOptions, RmOptions, sync as fs};
use rt::{Error, Result, num, path};
use serde_json::json;

/// The database the index writes to and reads from.
pub use ::sqlite::Database as SqliteDatabase;

/// The native driver used by the file lifecycle.
#[derive(Clone, Copy)]
pub struct SqliteDriver {
    pub open: fn(&str) -> Result<SqliteDatabase>,
}

/// SQLite, or `None` when it cannot load here (never, in this build).
pub static DEFAULT_SQLITE_DRIVER: Option<SqliteDriver> = Some(SqliteDriver { open: open_database });

/// Why [`DEFAULT_SQLITE_DRIVER`] is `None`, for the one log line that says so.
pub static DEFAULT_SQLITE_DRIVER_ERROR: Option<&str> = None;

fn open_database(file_path: &str) -> Result<SqliteDatabase> {
    SqliteDatabase::new(file_path)
}

/// [`open_index_file`]'s answer.
pub struct OpenedIndexFile {
    pub db: SqliteDatabase,
    /// True when the file was deleted and recreated empty on this open.
    pub rebuilt: bool,
}

/// What [`open_index_file`] opens.
pub struct OpenIndexFileInput<'a> {
    pub file_path: &'a str,
    pub driver: &'a SqliteDriver,
    pub logger: &'a dyn AdapterLogger,
}

/// Open `file_path` as a thread index: WAL, `synchronous=NORMAL`, 0600, `quick_check` clean and at
/// [`INDEX_SCHEMA_VERSION`](super::schema::INDEX_SCHEMA_VERSION) (an empty file gets the schema). Anything else deletes the file and its
/// siblings and starts over once; `None` when even that fails (the index then runs unavailable). Never fails.
pub fn open_index_file(input: OpenIndexFileInput<'_>) -> Option<OpenedIndexFile> {
    let OpenIndexFileInput { file_path, driver, logger } = input;
    let warn = |line: &str, error: &Error| logger.warn(line, Some(json!({ "filePath": file_path, "error": describe_error(error) }).into()));
    if let Err(error) = fs::mkdir(&path::dirname(file_path), MkdirOptions { recursive: true, mode: 0o700 }) {
        warn("agent-host: thread index directory is unusable; running without an index", &error);
        return None;
    }

    match open_verified(file_path, driver) {
        Ok(db) => return Some(OpenedIndexFile { db, rebuilt: false }),
        // Expected on a first boot after a schema bump, so it is not an error, but it does mean every thread is re-indexed from its log.
        Err(error) => warn("agent-host: thread index is unusable; deleting and rebuilding it", &error),
    }

    match remove_index_files(file_path).and_then(|()| open_verified(file_path, driver)) {
        Ok(db) => Some(OpenedIndexFile { db, rebuilt: true }),
        Err(error) => {
            warn("agent-host: thread index could not be recreated; running without an index", &error);
            None
        }
    }
}

/// Deletes the main file plus every sibling SQLite may leave behind.
pub fn remove_index_files(file_path: &str) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        fs::rm(&format!("{file_path}{suffix}"), RmOptions::FORCE)?;
    }
    Ok(())
}

fn open_verified(file_path: &str, driver: &SqliteDriver) -> Result<SqliteDatabase> {
    // Created 0600 BEFORE SQLite touches it, so the WAL and shared-memory siblings, which SQLite creates with the main file's mode, are
    // private from their first byte. An empty file is a valid empty database.
    fs::close(fs::open_with_mode(file_path, "a", 0o600)?)?;
    chmod_private(file_path);

    let db = (driver.open)(file_path)?;
    match verify(&db, file_path) {
        Ok(()) => Ok(db),
        Err(error) => {
            // Already unusable; the caller deletes the file next.
            let _ = db.close();
            Err(error)
        }
    }
}

fn verify(db: &SqliteDatabase, file_path: &str) -> Result<()> {
    // Garbage in the file surfaces here, as SQLITE_NOTADB.
    db.pragma("journal_mode = WAL")?;
    db.pragma("synchronous = NORMAL")?;
    let check = db.pragma_simple("quick_check")?;
    if check.as_ref().and_then(SqlValue::as_str) != Some("ok") {
        let check = check.map_or_else(|| "undefined".to_owned(), |check| rt::json::string(&check.to_json()));
        return Err(Error::new(format!("quick_check failed: {check}")));
    }
    match read_schema_version(db)? {
        None => create_schema(db)?,
        Some(version) if version != INDEX_SCHEMA_VERSION as f64 => {
            return Err(Error::new(format!("schema version {}, expected {INDEX_SCHEMA_VERSION}", num::to_string(version))));
        }
        Some(_) => assert_tables_present(db)?,
    }
    for suffix in ["-wal", "-shm"] {
        let sibling = format!("{file_path}{suffix}");
        if fs::exists(&sibling) {
            chmod_private(&sibling);
        }
    }
    Ok(())
}

/// `None` for an empty database, the recorded version otherwise. Fails on a foreign file.
fn read_schema_version(db: &SqliteDatabase) -> Result<Option<f64>> {
    let tables = table_names(db)?;
    if tables.is_empty() {
        return Ok(None);
    }
    if !tables.contains("meta") {
        return Err(Error::new("not a thread index (no meta table)"));
    }
    let row = db.prepare("SELECT value FROM meta WHERE key = ?")?.get(SCHEMA_VERSION_KEY)?;
    // `Number(row?.value)`.
    let version = match row.as_ref().and_then(|row| row.get("value")) {
        None => f64::NAN,
        Some(SqlValue::Null) => 0.0,
        Some(SqlValue::Text(text)) => num::number(text),
        Some(SqlValue::Blob(bytes)) => num::number(&String::from_utf8_lossy(bytes)),
        Some(number) => number.as_f64().unwrap_or(f64::NAN),
    };
    if !version.is_finite() || version.fract() != 0.0 {
        return Err(Error::new("thread index has no schema version"));
    }
    Ok(Some(version))
}

fn assert_tables_present(db: &SqliteDatabase) -> Result<()> {
    let tables = table_names(db)?;
    let missing: Vec<&str> = INDEX_TABLES.into_iter().filter(|name| !tables.contains(*name)).collect();
    if !missing.is_empty() {
        return Err(Error::new(format!("thread index is missing {}", missing.join(", "))));
    }
    Ok(())
}

fn table_names(db: &SqliteDatabase) -> Result<IndexSet<String>> {
    let rows = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?.all(())?;
    Ok(rows.iter().filter_map(|row| row.text("name").map(str::to_owned)).collect())
}

fn create_schema(db: &SqliteDatabase) -> Result<()> {
    db.transaction(|| {
        for statement in SCHEMA_STATEMENTS {
            db.exec(statement)?;
        }
        db.prepare("INSERT INTO meta (key, value) VALUES (?, ?)")?
            .run((SCHEMA_VERSION_KEY, INDEX_SCHEMA_VERSION.to_string()))?;
        Ok(())
    })
}

fn chmod_private(path: &str) {
    // Best effort off POSIX; the file was created 0600 anyway.
    let _ = fs::chmod(path, 0o600);
}

/// The text a log line gives an error.
pub fn describe_error(error: &Error) -> String {
    error.message().to_owned()
}

#[cfg(test)]
#[path = "sqlite_test.rs"]
mod sqlite_test;
