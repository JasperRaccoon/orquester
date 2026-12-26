//! `SqliteError` and its codes.
use rt_core::{Error, ErrorClass};
use rusqlite::ffi;
use std::borrow::Cow;
use std::ffi::CStr;

/// `Database.SqliteError`: an error SQLite itself raised. Misuse of the API is a `TypeError` or `RangeError` instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteError {
    /// SQLite's own text, e.g. `UNIQUE constraint failed: t.id`.
    pub message: String,
    /// The extended result code's name, e.g. `SQLITE_BUSY`, `SQLITE_CONSTRAINT_UNIQUE`.
    pub code: String,
}

impl ErrorClass for SqliteError {
    fn name(&self) -> Cow<'static, str> {
        "SqliteError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code"]
    }
}

/// The error a failed call left on the connection.
///
/// # Safety
/// `db` is a connection `sqlite3_open_v2` returned and that is not closed yet (or null, after an allocation failure).
pub(crate) unsafe fn last_error(db: *mut ffi::sqlite3) -> Error {
    // SAFETY: both calls accept any open connection (and null); the message is copied before the next call on it.
    unsafe {
        let code = ffi::sqlite3_extended_errcode(db);
        SqliteError { message: text(ffi::sqlite3_errmsg(db)), code: code_name(code) }.into()
    }
}

/// An error known only by its code.
pub(crate) fn code_error(code: i32) -> Error {
    // SAFETY: `sqlite3_errstr` returns a static string for every code.
    SqliteError { message: unsafe { text(ffi::sqlite3_errstr(code)) }, code: code_name(code) }.into()
}

/// A C string as JavaScript reads it: invalid UTF-8 becomes U+FFFD.
///
/// # Safety
/// `s` is null or a NUL-terminated string that outlives the call.
pub(crate) unsafe fn text(s: *const std::ffi::c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: the caller's contract.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

macro_rules! codes {
    ($($name:ident)*) => {
        fn known(code: i32) -> Option<&'static str> {
            $(if code == ffi::$name { return Some(stringify!($name)); })*
            None
        }
    };
}
codes!(
    SQLITE_OK SQLITE_ERROR SQLITE_INTERNAL SQLITE_PERM SQLITE_ABORT SQLITE_BUSY SQLITE_LOCKED SQLITE_NOMEM SQLITE_READONLY
    SQLITE_INTERRUPT SQLITE_IOERR SQLITE_CORRUPT SQLITE_NOTFOUND SQLITE_FULL SQLITE_CANTOPEN SQLITE_PROTOCOL SQLITE_EMPTY
    SQLITE_SCHEMA SQLITE_TOOBIG SQLITE_CONSTRAINT SQLITE_MISMATCH SQLITE_MISUSE SQLITE_NOLFS SQLITE_AUTH SQLITE_FORMAT
    SQLITE_RANGE SQLITE_NOTADB SQLITE_NOTICE SQLITE_WARNING SQLITE_ROW SQLITE_DONE
    SQLITE_ERROR_MISSING_COLLSEQ SQLITE_ERROR_RETRY SQLITE_ERROR_SNAPSHOT
    SQLITE_IOERR_READ SQLITE_IOERR_SHORT_READ SQLITE_IOERR_WRITE SQLITE_IOERR_FSYNC SQLITE_IOERR_DIR_FSYNC
    SQLITE_IOERR_TRUNCATE SQLITE_IOERR_FSTAT SQLITE_IOERR_UNLOCK SQLITE_IOERR_RDLOCK SQLITE_IOERR_DELETE
    SQLITE_IOERR_BLOCKED SQLITE_IOERR_NOMEM SQLITE_IOERR_ACCESS SQLITE_IOERR_CHECKRESERVEDLOCK SQLITE_IOERR_LOCK
    SQLITE_IOERR_CLOSE SQLITE_IOERR_DIR_CLOSE SQLITE_IOERR_SHMOPEN SQLITE_IOERR_SHMSIZE SQLITE_IOERR_SHMLOCK
    SQLITE_IOERR_SHMMAP SQLITE_IOERR_SEEK SQLITE_IOERR_DELETE_NOENT SQLITE_IOERR_MMAP SQLITE_IOERR_GETTEMPPATH
    SQLITE_IOERR_CONVPATH SQLITE_IOERR_VNODE SQLITE_IOERR_AUTH SQLITE_IOERR_BEGIN_ATOMIC SQLITE_IOERR_COMMIT_ATOMIC
    SQLITE_IOERR_ROLLBACK_ATOMIC SQLITE_IOERR_DATA SQLITE_IOERR_CORRUPTFS SQLITE_IOERR_IN_PAGE
    SQLITE_LOCKED_SHAREDCACHE SQLITE_LOCKED_VTAB SQLITE_BUSY_RECOVERY SQLITE_BUSY_SNAPSHOT
    SQLITE_CANTOPEN_NOTEMPDIR SQLITE_CANTOPEN_ISDIR SQLITE_CANTOPEN_FULLPATH SQLITE_CANTOPEN_CONVPATH
    SQLITE_CANTOPEN_DIRTYWAL SQLITE_CANTOPEN_SYMLINK SQLITE_CORRUPT_VTAB SQLITE_CORRUPT_SEQUENCE SQLITE_CORRUPT_INDEX
    SQLITE_READONLY_RECOVERY SQLITE_READONLY_CANTLOCK SQLITE_READONLY_ROLLBACK SQLITE_READONLY_DBMOVED
    SQLITE_READONLY_CANTINIT SQLITE_READONLY_DIRECTORY SQLITE_ABORT_ROLLBACK
    SQLITE_CONSTRAINT_CHECK SQLITE_CONSTRAINT_COMMITHOOK SQLITE_CONSTRAINT_FOREIGNKEY SQLITE_CONSTRAINT_FUNCTION
    SQLITE_CONSTRAINT_NOTNULL SQLITE_CONSTRAINT_PRIMARYKEY SQLITE_CONSTRAINT_TRIGGER SQLITE_CONSTRAINT_UNIQUE
    SQLITE_CONSTRAINT_VTAB SQLITE_CONSTRAINT_ROWID SQLITE_CONSTRAINT_PINNED SQLITE_CONSTRAINT_DATATYPE
    SQLITE_NOTICE_RECOVER_WAL SQLITE_NOTICE_RECOVER_ROLLBACK SQLITE_NOTICE_RBU SQLITE_WARNING_AUTOINDEX SQLITE_AUTH_USER
    SQLITE_OK_LOAD_PERMANENTLY SQLITE_OK_SYMLINK
);

fn code_name(code: i32) -> String {
    known(code).map_or_else(|| format!("UNKNOWN_SQLITE_ERROR_{code}"), str::to_owned)
}
