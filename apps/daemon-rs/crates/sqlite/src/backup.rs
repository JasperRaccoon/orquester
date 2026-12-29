//! `db.backup()`: SQLite's online backup, a slice at a time so the event loop keeps running.
use crate::Database;
use crate::database::{directory_exists, js_trim, open_handle};
use crate::error::{code_error, last_error};
use rt_core::{Error, Result, c_string};
use rusqlite::ffi;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::ffi::c_int;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// How far a backup is; with `remaining_pages` 0 it is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupProgress {
    pub total_pages: i64,
    pub remaining_pages: i64,
}

/// `backup(destination, options)`.
#[derive(Default)]
pub struct BackupOptions {
    /// Which attached database to copy; `None` is `main`.
    pub attached: Option<String>,
    /// Called after each slice; returns how many pages to copy in the next one (`None`: unchanged, 100 at first; 0 pauses).
    pub progress: Option<Box<dyn FnMut(BackupProgress) -> Option<i64>>>,
}

pub(crate) struct BackupHandle {
    dest: *mut ffi::sqlite3,
    backup: *mut ffi::sqlite3_backup,
    alive: Cell<bool>,
    /// The new file to delete unless the copy completes.
    unlink: Cell<Option<PathBuf>>,
}
impl BackupHandle {
    pub(crate) fn close(&self) {
        if self.alive.replace(false) {
            // SAFETY: both handles are released exactly once, here, while the source connection is still open.
            unsafe {
                ffi::sqlite3_backup_finish(self.backup);
                ffi::sqlite3_close(self.dest);
            }
            if let Some(path) = self.unlink.take() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}
impl Drop for BackupHandle {
    fn drop(&mut self) {
        self.close();
    }
}

impl Database {
    /// Copies the database into `filename`, replacing what is there; the connection stays usable meanwhile. A failed or
    /// dropped backup deletes the file it created.
    pub async fn backup(&self, filename: &str, options: BackupOptions) -> Result<BackupProgress> {
        let filename = js_trim(filename);
        let attached = options.attached.as_deref().unwrap_or("main");
        let mut progress_handler = options.progress;
        if filename.is_empty() {
            return Err(Error::type_error("Backup filename cannot be an empty string"));
        }
        if filename == ":memory:" {
            return Err(Error::type_error("Invalid backup filename \":memory:\""));
        }
        if attached.is_empty() {
            return Err(Error::type_error("The \"attached\" option cannot be an empty string"));
        }
        if !directory_exists(filename) {
            return Err(Error::type_error("Cannot save backup because the directory does not exist"));
        }
        let new_file = (!Path::new(filename).exists()).then(|| PathBuf::from(filename));
        let handle = self.start_backup(attached, filename, new_file)?;
        let mut rate: c_int = 0;
        let mut use_default = true;
        loop {
            // `setImmediate`.
            tokio::task::yield_now().await;
            self.check_open()?;
            // SAFETY: closing the connection closes its backups first, so an open one means a live backup.
            let status = unsafe { ffi::sqlite3_backup_step(handle.backup, rate) } & 0xff;
            if !matches!(status, ffi::SQLITE_OK | ffi::SQLITE_DONE | ffi::SQLITE_BUSY) {
                return Err(code_error(status));
            }
            if status == ffi::SQLITE_DONE {
                handle.unlink.take();
            }
            // SAFETY: as above.
            let progress = unsafe {
                BackupProgress {
                    total_pages: ffi::sqlite3_backup_pagecount(handle.backup).into(),
                    remaining_pages: ffi::sqlite3_backup_remaining(handle.backup).into(),
                }
            };
            if progress.remaining_pages == 0 {
                handle.close();
                return Ok(progress);
            }
            if std::mem::take(&mut use_default) {
                rate = 100;
            }
            if let Some(pages) = progress_handler.as_mut().and_then(|f| f(progress)) {
                rate = pages.clamp(0, i32::MAX.into()) as c_int;
            }
        }
    }

    fn start_backup(&self, attached: &str, filename: &str, unlink: Option<PathBuf>) -> Result<Rc<BackupHandle>> {
        self.check_open()?;
        let dest = open_handle(filename, ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE, c_int::MAX)?;
        // SAFETY: both connections are open and the names outlive the call; the error is read before `dest` is closed.
        let backup = unsafe {
            let backup = ffi::sqlite3_backup_init(dest, c"main".as_ptr(), self.handle(), c_string(attached).as_ptr());
            if backup.is_null() {
                let error = last_error(dest);
                ffi::sqlite3_close(dest);
                return Err(error);
            }
            backup
        };
        let handle = Rc::new(BackupHandle { dest, backup, alive: Cell::new(true), unlink: Cell::new(unlink) });
        self.add_backup(&handle);
        Ok(handle)
    }
}
