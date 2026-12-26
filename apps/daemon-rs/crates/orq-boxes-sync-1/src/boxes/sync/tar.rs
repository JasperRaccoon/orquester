//! Port of apps/daemon/src/boxes/sync/tar.ts
//!
//! Config sync: a minimal tar writer for bulk pushes (`tar-write` channels): regular files only (POSIX ustar headers, a pax `path` record
//! for names ustar cannot hold), each file's mode and whole-second mtime, owner 0. Directories are not archived: the extracting `tar`
//! creates the parents of every entry itself, and sync creates empty ones on its own.
//!
//! The bytes come from each file's host realpath as it is when the packer reaches it; the header names the size an `fstat` gave at open, and
//! a file that shrinks meanwhile is padded with zeros (its host hash then moves, so the next pass pushes it again). A file that cannot be
//! opened is left out of the archive and of [`pack_tar`]'s `written` map.
use indexmap::IndexMap;
use rt::Result;
use rt::stream::{Bytes, Generator};
use std::cell::RefCell;
use std::rc::Rc;

/// One file to archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TarFileEntry {
    /// POSIX path inside the archive (relative, plain names only).
    pub name: String,
    /// Host file the bytes come from.
    pub source: String,
    pub mode: i64,
}

/// The header block(s) of one file: a pax extended header first when ustar cannot hold its name. Fails with a `RangeError` when a number does
/// not fit its field.
pub fn file_header(name: &str, size: i64, mode: i64, mtime_ms: f64) -> Result<Vec<u8>> {
    todo!()
}

/// The archive of `entries`, as chunks: `Readable::from_stream(pack_tar(..))`. `written` gets each archived entry's byte count (by name);
/// `on_entry` runs after each entry's bytes were handed on.
pub fn pack_tar(entries: Vec<TarFileEntry>, written: Rc<RefCell<IndexMap<String, i64>>>, on_entry: Option<Rc<dyn Fn(&str)>>) -> Generator<Bytes> {
    todo!()
}
