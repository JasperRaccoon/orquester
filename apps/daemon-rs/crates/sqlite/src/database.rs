//! `Database`.
use crate::error::last_error;
use crate::statement::Statement;
use crate::{Row, Value};
use rt_core::{Error, Result, c_string};
use rusqlite::ffi;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::{c_char, c_int};
use std::path::Path;
use std::ptr;
use std::rc::Rc;

/// `new Database(path, options)`. `Default` is better-sqlite3's: read-write, created when missing, a 5 s busy timeout.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub readonly: bool,
    /// Fail with `SQLITE_CANTOPEN` instead of creating the file. `readonly` implies it.
    pub file_must_exist: bool,
    /// How long, in milliseconds, a call BLOCKS for another connection's lock before `SQLITE_BUSY`. `None` is 5000.
    pub timeout: Option<i64>,
}

/// V8's longest string: the largest value or SQL text a connection takes.
const MAX_STRING_SIZE: c_int = (1 << 29) - 24;

/// An open connection. Cloning shares it, as copying the reference does in JavaScript; it closes with
/// [`Database::close`], or when it and all its statements are dropped.
#[derive(Clone)]
pub struct Database(Rc<Inner>);

struct Inner {
    handle: *mut ffi::sqlite3,
    open: Cell<bool>,
    name: String,
    /// Every handle not finalized yet.
    stmts: RefCell<HashSet<*mut ffi::sqlite3_stmt>>,
}

impl Inner {
    fn close(&self) {
        if !self.open.replace(false) {
            return;
        }
        // SAFETY: each handle is in the set exactly while it is not finalized, and statements check `open` before using
        // theirs. With them gone, `sqlite3_close` cannot be refused.
        unsafe {
            for stmt in self.stmts.take() {
                ffi::sqlite3_finalize(stmt);
            }
            ffi::sqlite3_close(self.handle);
        }
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.close();
    }
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database").field("name", &self.0.name).field("open", &self.0.open.get()).finish_non_exhaustive()
    }
}

/// What `String.prototype.trim` strips.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

/// `fs.existsSync(path.dirname(filename))`.
fn directory_exists(filename: &str) -> bool {
    match Path::new(filename).parent() {
        Some(dir) if dir.as_os_str().is_empty() => Path::new(".").exists(),
        Some(dir) => dir.exists(),
        None => true,
    }
}

/// Opens a connection and reports extended result codes on it.
fn open_handle(filename: &str, flags: c_int) -> Result<*mut ffi::sqlite3> {
    let filename = c_string(filename);
    let mut handle = ptr::null_mut();
    // SAFETY: the arguments outlive the call; a failed open still yields a handle, which holds the error until it is closed.
    unsafe {
        if ffi::sqlite3_open_v2(filename.as_ptr(), &mut handle, flags, ptr::null()) != ffi::SQLITE_OK {
            let error = last_error(handle);
            ffi::sqlite3_close(handle);
            return Err(error);
        }
        ffi::sqlite3_extended_result_codes(handle, 1);
        ffi::sqlite3_limit(handle, ffi::SQLITE_LIMIT_LENGTH, MAX_STRING_SIZE);
    }
    Ok(handle)
}

impl Database {
    /// `new Database(filename)`: a path, `":memory:"`, or `""` for a temporary file.
    pub fn new(filename: &str) -> Result<Self> {
        Self::open(filename, Options::default())
    }

    /// `new Database(filename, options)`.
    pub fn open(filename: &str, options: Options) -> Result<Self> {
        let given = filename;
        let filename = js_trim(filename);
        let memory = filename.is_empty() || filename == ":memory:";
        let timeout = options.timeout.unwrap_or(5000);
        if options.readonly && memory {
            return Err(Error::type_error("In-memory/temporary databases cannot be readonly"));
        }
        if timeout < 0 {
            return Err(Error::type_error("Expected the \"timeout\" option to be a positive integer"));
        }
        let Ok(timeout) = c_int::try_from(timeout) else {
            return Err(Error::range_error("Option \"timeout\" cannot be greater than 2147483647"));
        };
        if !memory && !filename.starts_with("file:") && !directory_exists(filename) {
            return Err(Error::type_error("Cannot open database because the directory does not exist"));
        }
        let handle = open_handle(
            filename,
            match (options.readonly, options.file_must_exist) {
                (true, _) => ffi::SQLITE_OPEN_READONLY,
                (_, true) => ffi::SQLITE_OPEN_READWRITE,
                _ => ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
            },
        )?;
        // SAFETY: `handle` was just opened.
        unsafe {
            ffi::sqlite3_busy_timeout(handle, timeout);
            ffi::sqlite3_limit(handle, ffi::SQLITE_LIMIT_SQL_LENGTH, MAX_STRING_SIZE);
            ffi::sqlite3_db_config(handle, ffi::SQLITE_DBCONFIG_DEFENSIVE, 1 as c_int, ptr::null_mut::<c_int>());
        }
        Ok(Self(Rc::new(Inner {
            handle,
            open: Cell::new(true),
            name: given.to_owned(),
            stmts: RefCell::default(),
        })))
    }

    /// The file name it was opened with.
    pub fn name(&self) -> &str {
        &self.0.name
    }
    /// `db.open`.
    pub fn is_open(&self) -> bool {
        self.0.open.get()
    }
    /// Whether a transaction is open on the connection.
    pub fn in_transaction(&self) -> bool {
        // SAFETY: the handle is used only while the connection is open.
        self.is_open() && unsafe { ffi::sqlite3_get_autocommit(self.0.handle) == 0 }
    }

    /// Compiles exactly one statement.
    pub fn prepare(&self, source: &str) -> Result<Statement> {
        self.check_open()?;
        let handle = self.compile(source, ffi::SQLITE_PREPARE_PERSISTENT)?;
        Ok(Statement::from_handle(self.clone(), handle, source, false))
    }

    /// Runs every statement of a script, discarding rows. Stops at the first error; what ran before it stays.
    pub fn exec(&self, source: &str) -> Result<()> {
        self.check_open()?;
        let source = c_string(source);
        let mut sql = source.as_ptr();
        // SAFETY: `sql` always points into `source` (the tail SQLite returns does), which ends in a NUL; each handle is
        // finalized in the iteration that prepared it.
        unsafe {
            loop {
                while is_skipped(*sql) {
                    sql = sql.add(1);
                }
                let mut stmt = ptr::null_mut();
                let mut tail = ptr::null();
                let mut status = ffi::sqlite3_prepare_v2(self.0.handle, sql, -1, &mut stmt, &mut tail);
                sql = tail;
                if !stmt.is_null() {
                    while ffi::sqlite3_step(stmt) == ffi::SQLITE_ROW {}
                    status = ffi::sqlite3_finalize(stmt);
                }
                if status != ffi::SQLITE_OK {
                    return Err(last_error(self.0.handle));
                }
                if stmt.is_null() {
                    return Ok(());
                }
            }
        }
    }

    /// `db.pragma(source)`: every row the pragma returns.
    pub fn pragma(&self, source: &str) -> Result<Vec<Row>> {
        self.pragma_statement(source)?.all(())
    }
    /// `db.pragma(source, { simple: true })`: the first column of the first row, or `None` for `undefined`.
    pub fn pragma_simple(&self, source: &str) -> Result<Option<Value>> {
        let row = self.pragma_statement(source)?.get(())?;
        Ok(row.map(|row| row.values.into_iter().next().unwrap_or_default()))
    }
    fn pragma_statement(&self, source: &str) -> Result<Statement> {
        let source = format!("PRAGMA {source}");
        self.check_open()?;
        let handle = self.compile(&source, 0)?;
        Ok(Statement::from_handle(self.clone(), handle, &source, true))
    }

    /// `db.transaction(fn)()`: runs `f` now between BEGIN and COMMIT, rolled back when it returns an error, which is
    /// passed on. Inside another transaction it is a savepoint, so only its own work is undone.
    pub fn transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        const SAVEPOINT: &str = "`\t_bs3.\t`";
        let nested = self.in_transaction();
        let control = |sql: &str| self.prepare(sql)?.run(()).map(drop);
        let savepoint = |verb: &str| control(&format!("{verb} {SAVEPOINT}"));
        if nested {
            savepoint("SAVEPOINT")?;
        } else {
            control("BEGIN")?;
        }
        let after = || if nested { savepoint("RELEASE") } else { control("COMMIT") };
        match f().and_then(|value| after().map(|()| value)) {
            Ok(value) => Ok(value),
            Err(error) => {
                // SQLite itself rolls back on some errors (a full disk, an interrupt): then there is nothing to undo.
                if self.in_transaction() {
                    if nested {
                        savepoint("ROLLBACK TO")?;
                        after()?;
                    } else {
                        control("ROLLBACK")?;
                    }
                }
                Err(error)
            }
        }
    }

    /// Closes the connection and finalizes its statements, which then fail with a `TypeError`. A second call does nothing.
    pub fn close(&self) -> Result<()> {
        self.0.close();
        Ok(())
    }

    /// Compiles `source` and records its handle.
    fn compile(&self, source: &str, flags: std::ffi::c_uint) -> Result<*mut ffi::sqlite3_stmt> {
        let sql = c_string(source);
        let bytes = sql.as_bytes_with_nul();
        // Also a script SQLite would refuse as too big must reach it, so that the error is SQLite's.
        let len = c_int::try_from(bytes.len()).unwrap_or(-1);
        let mut stmt = ptr::null_mut();
        let mut tail = ptr::null();
        // SAFETY: callers checked that the connection is open; `sql` outlives the calls, and `tail` points into it.
        unsafe {
            if ffi::sqlite3_prepare_v3(self.0.handle, sql.as_ptr(), len, flags, &mut stmt, &mut tail) != ffi::SQLITE_OK {
                return Err(last_error(self.0.handle));
            }
            if stmt.is_null() {
                return Err(Error::range_error("The supplied SQL string contains no statements"));
            }
            let rest = &bytes[tail.offset_from(sql.as_ptr()) as usize..bytes.len() - 1];
            if !only_blanks_and_comments(rest) {
                ffi::sqlite3_finalize(stmt);
                return Err(Error::range_error("The supplied SQL string contains more than one statement"));
            }
        }
        self.0.stmts.borrow_mut().insert(stmt);
        Ok(stmt)
    }

    /// Finalizes a dropped statement's handle.
    pub(crate) fn release(&self, handle: *mut ffi::sqlite3_stmt) {
        if self.is_open() && self.0.stmts.borrow_mut().remove(&handle) {
            // SAFETY: a handle in the set is not finalized, and its statement was its only user.
            unsafe { ffi::sqlite3_finalize(handle) };
        }
    }

    pub(crate) fn handle(&self) -> *mut ffi::sqlite3 {
        self.0.handle
    }
    pub(crate) fn check_open(&self) -> Result<()> {
        if self.is_open() {
            return Ok(());
        }
        Err(Error::type_error("The database connection is not open"))
    }
}

/// What may stand between statements.
fn is_skipped(c: c_char) -> bool {
    matches!(c as u8, b' ' | b';' | b'\t'..=b'\r')
}

fn only_blanks_and_comments(mut rest: &[u8]) -> bool {
    while let Some(&c) = rest.first() {
        if is_skipped(c as c_char) {
            rest = &rest[1..];
        } else if rest.starts_with(b"/*") {
            rest = &rest[2..];
            rest = rest.windows(2).position(|w| w == b"*/").map_or(&[], |end| &rest[end + 2..]);
        } else if rest.starts_with(b"--") {
            rest = rest.iter().position(|c| *c == b'\n').map_or(&[], |end| &rest[end + 1..]);
        } else {
            return false;
        }
    }
    true
}
