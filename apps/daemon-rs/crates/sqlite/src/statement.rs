//! `Statement` and its iterator.
use crate::error::{last_error, text};
use crate::params::{Params, bind};
use crate::row::{Columns, Mode};
use crate::{Database, Row, Value};
use rt_core::{Error, Result};
use rusqlite::ffi;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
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

/// One entry of `columns()`: the result name, and where the value comes from (`null` for an expression).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDefinition {
    pub name: String,
    pub column: Option<String>,
    pub table: Option<String>,
    pub database: Option<String>,
    #[serde(rename = "type")]
    pub r#type: Option<String>,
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
    readonly: bool,
    /// Goes back to the connection's pool instead of being finalized.
    pooled: bool,
    bound: Cell<bool>,
    /// An iterator over it is alive.
    locked: Cell<bool>,
    safe_ints: Cell<bool>,
    mode: Cell<Mode>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.db.release(self.handle, self.pooled.then_some(self.source.as_str()));
    }
}

impl std::fmt::Debug for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Statement").field("source", &self.0.source).field("reader", &self.0.returns_data).finish_non_exhaustive()
    }
}

impl Statement {
    /// `handle` is owned by the statement from here on.
    pub(crate) fn from_handle(db: Database, handle: *mut ffi::sqlite3_stmt, source: &str, pragma: bool, pooled: bool) -> Self {
        // SAFETY: `handle` was just prepared (or taken from the pool) on the open connection `db`.
        let (columns, readonly) = unsafe { (ffi::sqlite3_column_count(handle), ffi::sqlite3_stmt_readonly(handle) != 0) };
        let safe_ints = Cell::new(db.default_safe_ints());
        Self(Rc::new(Inner {
            db,
            handle,
            source: source.to_owned(),
            returns_data: columns >= 1 || pragma,
            readonly,
            pooled,
            bound: Cell::new(false),
            locked: Cell::new(false),
            safe_ints,
            mode: Cell::new(Mode::Flat),
        }))
    }

    /// The SQL it was prepared from.
    pub fn source(&self) -> &str {
        &self.0.source
    }
    /// Whether it returns rows (use `get`/`all`/`iterate`) or not (use `run`).
    pub fn reader(&self) -> bool {
        self.0.returns_data
    }
    /// Whether it leaves the database file unchanged.
    pub fn readonly(&self) -> bool {
        self.0.readonly
    }
    /// Whether an iterator over it is still open.
    pub fn busy(&self) -> bool {
        self.0.locked.get() && self.0.db.is_open()
    }
    pub fn database(&self) -> &Database {
        &self.0.db
    }

    /// Runs it to its end, discarding any rows.
    pub fn run(&self, params: impl Params) -> Result<RunResult> {
        self.start(params, || self.0.db.check_no_iterators())?;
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
        self.start(params, || Ok(()))?;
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
        self.start(params, || Ok(()))?;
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

    /// The rows one at a time. Until the iterator is exhausted or dropped (`break`), the connection accepts only other reads.
    pub fn iterate(&self, params: impl Params) -> Result<StatementIterator> {
        self.require_reader()?;
        self.start(params, || Ok(()))?;
        self.0.locked.set(true);
        self.0.db.iterators().set(self.0.db.iterators().get() + 1);
        Ok(StatementIterator { stmt: self.clone(), alive: true, safe_ints: self.0.safe_ints.get(), mode: self.0.mode.get() })
    }

    /// Binds the parameters for good; the other methods then take none. Once per statement.
    pub fn bind(&self, params: impl Params) -> Result<Self> {
        if self.0.bound.get() {
            return Err(Error::type_error("The bind() method can only be invoked once per statement object"));
        }
        self.0.db.check_open()?;
        self.check_unlocked()?;
        // SAFETY: the connection is open and no iterator is stepping the statement.
        unsafe { bind(self.0.handle, params.into_params()) }?;
        self.0.bound.set(true);
        Ok(self.clone())
    }

    /// Rows are their first column: `row.value()`.
    pub fn pluck(&self, on: bool) -> Result<Self> {
        self.set_mode("pluck", Mode::Pluck, on)
    }
    /// Rows are arrays: `row.values()`, `row.to_json()`.
    pub fn raw(&self, on: bool) -> Result<Self> {
        self.set_mode("raw", Mode::Raw, on)
    }
    /// Rows are nested by table in `row.to_json()`.
    pub fn expand(&self, on: bool) -> Result<Self> {
        self.set_mode("expand", Mode::Expand, on)
    }
    fn set_mode(&self, method: &str, mode: Mode, on: bool) -> Result<Self> {
        if !self.0.returns_data {
            return Err(Error::type_error(format!("The {method}() method is only for statements that return data")));
        }
        self.check_unlocked()?;
        if on {
            self.0.mode.set(mode);
        } else if self.0.mode.get() == mode {
            self.0.mode.set(Mode::Flat);
        }
        Ok(self.clone())
    }
    /// Integers read as [`Value::BigInt`], exact beyond 2^53.
    pub fn safe_integers(&self, on: bool) -> Result<Self> {
        self.check_unlocked()?;
        self.0.safe_ints.set(on);
        Ok(self.clone())
    }

    /// The result columns and their origins.
    pub fn columns(&self) -> Result<Vec<ColumnDefinition>> {
        if !self.0.returns_data {
            return Err(Error::type_error("The columns() method is only for statements that return data"));
        }
        self.0.db.check_open()?;
        let handle = self.0.handle;
        // SAFETY: the connection is open, so `handle` is alive; every index is below the column count.
        Ok(unsafe {
            let origin = |s: *const std::ffi::c_char| (!s.is_null()).then(|| text(s));
            (0..ffi::sqlite3_column_count(handle))
                .map(|i| ColumnDefinition {
                    name: text(ffi::sqlite3_column_name(handle, i)),
                    column: origin(ffi::sqlite3_column_origin_name(handle, i)),
                    table: origin(ffi::sqlite3_column_table_name(handle, i)),
                    database: origin(ffi::sqlite3_column_database_name(handle, i)),
                    r#type: origin(ffi::sqlite3_column_decltype(handle, i)),
                })
                .collect()
        })
    }

    fn require_reader(&self) -> Result<()> {
        if self.0.returns_data {
            return Ok(());
        }
        Err(Error::type_error("This statement does not return data. Use run() instead"))
    }
    fn check_unlocked(&self) -> Result<()> {
        if self.0.locked.get() {
            return Err(Error::type_error("This statement is busy executing a query"));
        }
        Ok(())
    }
    /// The checks and the binding every execution starts with.
    fn start(&self, params: impl Params, also: impl FnOnce() -> Result<()>) -> Result<()> {
        self.0.db.check_open()?;
        self.check_unlocked()?;
        also()?;
        let params = params.into_params();
        if !self.0.bound.get() {
            // SAFETY: the connection is open and no iterator is stepping the statement.
            return unsafe { bind(self.0.handle, params) };
        }
        if !params.is_empty() {
            return Err(Error::type_error("This statement already has bound parameters"));
        }
        Ok(())
    }
    /// After the reset: a permanently bound statement keeps its parameters.
    fn finish(&self) {
        if !self.0.bound.get() {
            // SAFETY: only called while the connection is open.
            unsafe { ffi::sqlite3_clear_bindings(self.0.handle) };
        }
    }

    /// The current columns: a schema change can re-prepare the statement, so they are read after the first step.
    ///
    /// # Safety
    /// The connection is open.
    unsafe fn columns_now(&self) -> Rc<Columns> {
        let handle = self.0.handle;
        // SAFETY: the caller's contract.
        unsafe {
            let count = ffi::sqlite3_column_count(handle);
            let names = (0..count).map(|i| text(ffi::sqlite3_column_name(handle, i))).collect();
            let table = |i| {
                let name = ffi::sqlite3_column_table_name(handle, i);
                if name.is_null() { "$".to_owned() } else { text(name) }
            };
            let tables = if self.0.mode.get() == Mode::Expand { (0..count).map(table).collect() } else { Vec::new() };
            Rc::new(Columns { names, tables })
        }
    }

    /// # Safety
    /// The latest `sqlite3_step` returned a row, and `columns` was read since the statement was last prepared.
    unsafe fn row(&self, columns: &Rc<Columns>) -> Row {
        // SAFETY: the caller's contract.
        unsafe { read_row(self.0.handle, columns, self.0.mode.get(), self.0.safe_ints.get()) }
    }
}

/// # Safety
/// `handle` is on a row, and has (at least) `columns.names.len()` columns.
unsafe fn read_row(handle: *mut ffi::sqlite3_stmt, columns: &Rc<Columns>, mode: Mode, safe_ints: bool) -> Row {
    let count = if mode == Mode::Pluck { 1 } else { columns.names.len() };
    // SAFETY: the caller's contract.
    let values = (0..count as c_int).map(|i| unsafe { read_value(handle, i, safe_ints) }).collect();
    Row { mode, columns: columns.clone(), values }
}

/// # Safety
/// `handle` is on a row that has column `i`.
unsafe fn read_value(handle: *mut ffi::sqlite3_stmt, i: c_int, safe_ints: bool) -> Value {
    // SAFETY: the caller's contract; the pointers are valid until the next call on the column, and are copied at once.
    unsafe {
        let bytes = |ptr: *const u8| {
            let len = usize::try_from(ffi::sqlite3_column_bytes(handle, i)).unwrap_or(0);
            if ptr.is_null() || len == 0 { &[] } else { std::slice::from_raw_parts(ptr, len) }
        };
        match ffi::sqlite3_column_type(handle, i) {
            ffi::SQLITE_INTEGER if safe_ints => Value::BigInt(ffi::sqlite3_column_int64(handle, i)),
            ffi::SQLITE_INTEGER => Value::number(ffi::sqlite3_column_int64(handle, i)),
            ffi::SQLITE_FLOAT => Value::Real(ffi::sqlite3_column_double(handle, i)),
            ffi::SQLITE_TEXT => Value::Text(String::from_utf8_lossy(bytes(ffi::sqlite3_column_text(handle, i))).into_owned()),
            ffi::SQLITE_BLOB => Value::Blob(bytes(ffi::sqlite3_column_blob(handle, i).cast()).to_vec()),
            _ => Value::Null,
        }
    }
}

/// The rows of [`Statement::iterate`]. Dropping it is `break`: the statement and the connection are free again.
pub struct StatementIterator {
    stmt: Statement,
    alive: bool,
    safe_ints: bool,
    mode: Mode,
}

impl StatementIterator {
    fn cleanup(&mut self) {
        self.alive = false;
        self.stmt.0.locked.set(false);
        let iterators = self.stmt.0.db.iterators();
        iterators.set(iterators.get() - 1);
        // SAFETY: a connection with a live iterator cannot be closed.
        unsafe { ffi::sqlite3_reset(self.stmt.0.handle) };
    }
}

impl Iterator for StatementIterator {
    type Item = Result<Row>;
    /// An error ends the iteration.
    fn next(&mut self) -> Option<Self::Item> {
        if !self.alive {
            return None;
        }
        // SAFETY: a connection with a live iterator cannot be closed, so the handle is alive.
        unsafe {
            match ffi::sqlite3_step(self.stmt.0.handle) {
                ffi::SQLITE_ROW => Some(Ok(read_row(self.stmt.0.handle, &self.stmt.columns_now(), self.mode, self.safe_ints))),
                ffi::SQLITE_DONE => {
                    self.cleanup();
                    self.stmt.finish();
                    None
                }
                _ => {
                    self.cleanup();
                    let error = last_error(self.stmt.0.db.handle());
                    self.stmt.finish();
                    Some(Err(error))
                }
            }
        }
    }
}

impl Drop for StatementIterator {
    fn drop(&mut self) {
        if self.alive {
            self.cleanup();
            self.stmt.finish();
        }
    }
}
