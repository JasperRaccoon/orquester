//! Port of apps/daemon/src/knowledge/transfer/zip-writer.ts
//!
//! Knowledge Graph plugin: the graph file's zip writer (spec docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md,
//! "Constraints").
//!
//! A graph is tens of files per entry, so its file passes what the Agent Profile export's in-memory writer (`build_zip`) can hold: this one
//! appends each file to the zip on disk as it is added (one file in memory at a time) and writes the zip64 end records when there are more
//! than 65,535 entries, which `zip_js` (the importer's reader) reads.
//!
//! Its ceiling is `max_bytes` for the whole zip, far below 4 GiB (an import takes at most the shared upload limit), so no entry needs a zip64
//! size or offset and none is written. Past it, [`ZipFileWriter::add`] fails with [`ZipTooLargeError`].
//!
//! Regular files only (deflated at [`ZIP_DEFLATE_LEVEL`]; stored when that is not smaller), UTF-8 names, mode 0644; parent directories are
//! implied.
//!
//! **Many files at once off the event loop** ([`ZipFileWriter::add_many`]): the list goes to a worker thread (`zip_pack_worker.rs`) that reads
//! and deflates them several at a time and writes their records straight into the zip, in order; only the central directory comes back.
use rt::date::Date;
use rt::fs::FileHandle;
use rt::{ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// zlib's level for every entry: JSON and Markdown deflate nearly as small as at the default 6, several times faster.
pub const ZIP_DEFLATE_LEVEL: i32 = 3;

/// One file for [`ZipFileWriter::add_many`]: its name in the zip, and its bytes or the path to read them from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipItem {
    Path { name: String, path: String },
    Data { name: String, data: Vec<u8> },
}
impl ZipItem {
    pub fn name(&self) -> &str {
        match self {
            ZipItem::Path { name, .. } | ZipItem::Data { name, .. } => name,
        }
    }
}

/// The DOS date and time every entry carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZipStamp {
    pub time: u16,
    pub date: u16,
}

/// What [`zip_entry_records`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZipEntryRecords {
    /// Header, name, body.
    pub record: Vec<u8>,
    /// Central directory header, name.
    pub central: Vec<u8>,
}

/// One entry's records: the local one (header, name, body) written at `offset`, and the central directory one (header, name). `deflated`:
/// `data` deflated (stored instead when not smaller).
pub fn zip_entry_records(name: &str, data: &[u8], deflated: &[u8], offset: i64, stamp: ZipStamp) -> Result<ZipEntryRecords> {
    todo!()
}

/// Main thread -> `zip_pack_worker.rs`: append `items` to the zip at `path` from `offset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipPackRequest {
    pub path: String,
    pub offset: i64,
    /// The central directory's size so far (the ceiling counts it).
    pub central_bytes: i64,
    pub max_bytes: i64,
    pub stamp: ZipStamp,
    pub level: i32,
    pub items: Vec<ZipItem>,
}

/// `zip_pack_worker.rs` -> main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipPackReply {
    /// `{ ok: true }`. `centrals`: the added entries' central records, in order. A file gone meanwhile is skipped.
    Packed { offset: i64, centrals: Vec<u8>, entries: i64 },
    /// `{ ok: false }`.
    Failed { too_large: bool, error: String },
}

/// The zip would pass its ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipTooLargeError {
    pub max_bytes: i64,
}
impl ErrorClass for ZipTooLargeError {
    fn name(&self) -> Cow<'static, str> {
        "ZipTooLargeError".into()
    }
    fn message(&self) -> String {
        format!("The zip would be larger than {} bytes.", self.max_bytes)
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("maxBytes".to_owned(), self.max_bytes.into())])
    }
}

/// Options of [`ZipFileWriter::create`].
#[derive(Clone, Copy, Debug)]
pub struct ZipFileWriterOptions {
    /// The most the finished zip may weigh.
    pub max_bytes: i64,
    /// The date of every entry; now when `None`.
    pub when: Option<Date>,
}

/// A zip being written. Every method is awaited before the next is called; the state behind `&self` lets an `Rc` of it move into a `'static`
/// task.
pub struct ZipFileWriter {
    file: FileHandle,
    path: String,
    max_bytes: i64,
    stamp: ZipStamp,
}
impl ZipFileWriter {
    /// Creates `path` (it must not exist).
    pub async fn create(path: &str, options: ZipFileWriterOptions) -> Result<ZipFileWriter> {
        todo!()
    }
    /// Appends one file. `name` is its path in the zip (`a/b.txt`).
    pub async fn add(&self, name: &str, data: &[u8]) -> Result<()> {
        todo!()
    }
    /// Appends many files at once, in a worker thread (see the module header): read (a `Path`) and deflated several at a time, written in the
    /// order given. A `Path` gone meanwhile is skipped.
    pub async fn add_many(&self, items: Vec<ZipItem>) -> Result<()> {
        todo!()
    }
    /// Writes the central directory and closes the file; answers its size.
    pub async fn finish(&self) -> Result<i64> {
        todo!()
    }
    /// Closes the file without finishing it (the caller removes it).
    pub async fn abort(&self) {
        todo!()
    }
}

/// The end of central directory record, with the zip64 record and locator.
pub const END_RECORDS_MAX: i64 = 22 + 56 + 20;
