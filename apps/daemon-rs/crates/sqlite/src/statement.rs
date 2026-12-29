//! `Statement`.
use crate::error::{last_error, text};
use crate::params::{Params, bind};
use crate::{Database, Row, Value};
use rt_core::{Error, Result};
use rusqlite::ffi;
use serde::{Deserialize, Serialize};
use std::ffi::c_int;
use std::rc::Rc;

/// What `run` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    /// Rows this statement inserted, updated or deleted (triggers and foreign keys not counted).
    pub changes: i64,
    /// The connection's latest inserted rowid, whether or not this statement inserted. Exact, where JavaScript rounds beyond 2^53.
    pub last_insert_rowid: i64,
}

/// A prepared statement. Cloning shares it, as copying the reference does in JavaScript.
#[derive(Clone)]
pub struct Statement(Rc<Inner>);

struct Inner {
    db: Database,
    /// Finalized by `Database::close`, so it is used only behind `Database::check_open`.
    handle: *mut ffi::sqlite3_stmt,
    source: String,
    returns_data: bool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.db.release(self.handle);
    }
}

impl std::fmt::Debug for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Statement").field("source", &self.0.source).field("reader", &self.0.returns_data).finish_non_exhaustive()
    }
}

impl Statement {
    /// `handle` is owned by the statement from here on.
    pub(crate) fn from_handle(db: Database, handle: *mut ffi::sqlite3_stmt, source: &str, pragma: bool) -> Self {
        // SAFETY: `handle` was just prepared on the open connection `db`.
        let columns = unsafe { ffi::sqlite3_column_count(handle) };
        Self(Rc::new(Inner { db, handle, source: source.to_owned(), returns_data: columns >= 1 || pragma }))
    }

    /// Runs it to its end, discarding any rows.
    pub fn run(&self, params: impl Params) -> Result<RunResult> {
        self.start(params)?;
        let (db, handle) = (self.0.db.handle(), self.0.handle);
        // SAFETY: `start` checked that the connection is open, which keeps `handle` alive.
        let result = unsafe {
            let before = ffi::sqlite3_total_changes(db);
            ffi::sqlite3_step(handle);
            if ffi::sqlite3_reset(handle) == ffi::SQLITE_OK {
                let changes = if ffi::sqlite3_total_changes(db) == before { 0 } else { ffi::sqlite3_changes(db) };
                Ok(RunResult { changes: changes.into(), last_insert_rowid: ffi::sqlite3_last_insert_rowid(db) })
            } else {
                Err(last_error(db))
            }
        };
        self.finish();
        result
    }

    /// The first row, or `None` for `undefined`.
    pub fn get(&self, params: impl Params) -> Result<Option<Row>> {
        self.require_reader()?;
        self.start(params)?;
        // SAFETY: as in `run`.
        let result = unsafe {
            let result = match ffi::sqlite3_step(self.0.handle) {
                ffi::SQLITE_ROW => Ok(Some(self.row(&self.columns_now()))),
                ffi::SQLITE_DONE => Ok(None),
                _ => Err(()),
            };
            ffi::sqlite3_reset(self.0.handle);
            result.map_err(|()| last_error(self.0.db.handle()))
        };
        self.finish();
        result
    }

    /// Every row.
    pub fn all(&self, params: impl Params) -> Result<Vec<Row>> {
        self.require_reader()?;
        self.start(params)?;
        let mut rows = Vec::new();
        let mut columns = None;
        // SAFETY: as in `run`.
        let result = unsafe {
            while ffi::sqlite3_step(self.0.handle) == ffi::SQLITE_ROW {
                rows.push(self.row(columns.get_or_insert_with(|| self.columns_now())));
            }
            if ffi::sqlite3_reset(self.0.handle) == ffi::SQLITE_OK { Ok(rows) } else { Err(last_error(self.0.db.handle())) }
        };
        self.finish();
        result
    }

    fn require_reader(&self) -> Result<()> {
        if self.0.returns_data {
            return Ok(());
        }
        Err(Error::type_error("This statement does not return data. Use run() instead"))
    }
    /// The checks and the binding every execution starts with.
    fn start(&self, params: impl Params) -> Result<()> {
        self.0.db.check_open()?;
        // SAFETY: the connection is open, and every execution ends with a reset.
        unsafe { bind(self.0.handle, params.into_params()) }
    }
    /// After the reset: the next execution brings its own parameters.
    fn finish(&self) {
        // SAFETY: only called while the connection is open.
        unsafe { ffi::sqlite3_clear_bindings(self.0.handle) };
    }

    /// The current columns: a schema change can re-prepare the statement, so they are read after the first step.
    ///
    /// # Safety
    /// The connection is open.
    unsafe fn columns_now(&self) -> Rc<[String]> {
        let handle = self.0.handle;
        // SAFETY: the caller's contract.
        unsafe { (0..ffi::sqlite3_column_count(handle)).map(|i| text(ffi::sqlite3_column_name(handle, i))).collect() }
    }

    /// # Safety
    /// The latest `sqlite3_step` returned a row, and `columns` was read since the statement was last prepared.
    unsafe fn row(&self, columns: &Rc<[String]>) -> Row {
        // SAFETY: the caller's contract.
        let values = (0..columns.len() as c_int).map(|i| unsafe { read_value(self.0.handle, i) }).collect();
        Row { columns: columns.clone(), values }
    }
}

/// # Safety
/// `handle` is on a row that has column `i`.
unsafe fn read_value(handle: *mut ffi::sqlite3_stmt, i: c_int) -> Value {
    // SAFETY: the caller's contract; the pointers are valid until the next call on the column, and are copied at once.
    unsafe {
        let bytes = |ptr: *const u8| {
            let len = usize::try_from(ffi::sqlite3_column_bytes(handle, i)).unwrap_or(0);
            if ptr.is_null() || len == 0 { &[] } else { std::slice::from_raw_parts(ptr, len) }
        };
        match ffi::sqlite3_column_type(handle, i) {
            ffi::SQLITE_INTEGER => Value::number(ffi::sqlite3_column_int64(handle, i)),
            ffi::SQLITE_FLOAT => Value::Real(ffi::sqlite3_column_double(handle, i)),
            ffi::SQLITE_TEXT => Value::Text(String::from_utf8_lossy(bytes(ffi::sqlite3_column_text(handle, i))).into_owned()),
            ffi::SQLITE_BLOB => Value::Blob(bytes(ffi::sqlite3_column_blob(handle, i).cast()).to_vec()),
            _ => Value::Null,
        }
    }
}
