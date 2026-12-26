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
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use rt::{Error, Result};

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
    todo!()
}

/// Deletes the main file plus every sibling SQLite may leave behind.
pub fn remove_index_files(file_path: &str) -> Result<()> {
    todo!()
}

/// The text a log line gives an error.
pub fn describe_error(error: &Error) -> String {
    error.message().to_owned()
}
