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
use super::zip_pack_worker::zip_pack_worker;
use orq_root_5::ts_worker::{Worker, start_ts_worker};
use rt::date::Date;
use rt::fs::{FileHandle, open_with_mode};
use rt::zlib::{self, ZlibOptions};
use rt::{Deferred, Error, ErrorClass, Result, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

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
    let Ok(name_len) = u16::try_from(name.len()) else {
        return Err(Error::new(format!("\"{}…\" is too long a name for a zip.", str16::slice(name, 0, 80))));
    };
    let stored = deflated.len() >= data.len();
    let body = if stored { data } else { deflated };
    let method: u16 = if stored { 0 } else { 8 };

    // What both headers hold alike, from the flags to the name's length.
    let mut shared = Vec::with_capacity(22);
    shared.u16(0x0800); // UTF-8 names
    shared.u16(method);
    shared.u16(stamp.time);
    shared.u16(stamp.date);
    shared.u32(zlib::crc32(data));
    shared.u32(body.len() as u32);
    shared.u32(data.len() as u32);
    shared.u16(name_len);

    let mut record = Vec::with_capacity(30 + name.len() + body.len());
    record.u32(0x04034b50);
    record.u16(20);
    record.extend_from_slice(&shared);
    record.u16(0);
    record.extend_from_slice(name.as_bytes());
    record.extend_from_slice(body);

    let mut central = Vec::with_capacity(46 + name.len());
    central.u32(0x02014b50);
    central.u16((3 << 8) | 20); // made by unix
    central.u16(20);
    central.extend_from_slice(&shared);
    central.extend_from_slice(&[0; 8]); // no extra field, comment, disk or internal attributes
    central.u32((0o100000 | 0o644) << 16); // a regular file
    central.u32(offset as u32);
    central.extend_from_slice(name.as_bytes());
    Ok(ZipEntryRecords { record, central })
}

/// The little-endian numbers of a zip's records.
trait LittleEndian {
    fn u16(&mut self, value: u16);
    fn u32(&mut self, value: u32);
    fn u64(&mut self, value: u64);
}
impl LittleEndian for Vec<u8> {
    fn u16(&mut self, value: u16) {
        self.extend_from_slice(&value.to_le_bytes());
    }
    fn u32(&mut self, value: u32) {
        self.extend_from_slice(&value.to_le_bytes());
    }
    fn u64(&mut self, value: u64) {
        self.extend_from_slice(&value.to_le_bytes());
    }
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

/// A worker's answer to its one request, or how it ended without one; the worker is then ended. `name`: the worker, for the message.
pub(super) async fn ask_worker<Request, Reply>(worker: Worker<Request, Reply>, request: Request, name: &'static str) -> Result<Reply>
where
    Request: Send + 'static,
    Reply: Clone + Send + 'static,
{
    let answer = Deferred::<Result<Reply>>::new();
    let (on_message, on_error, on_exit) = (answer.clone(), answer.clone(), answer.clone());
    worker.message().once(move |reply| {
        on_message.resolve(Ok(reply.clone()));
    });
    worker.error().once(move |error| {
        on_error.reject(error.clone());
    });
    worker.exit().once(move |code| {
        on_exit.reject(Error::new(format!("The {name} worker stopped (exit {code}).")));
    });
    worker.post_message(request);
    let answered = answer.promise().await;
    worker.terminate().detach();
    answered
}

/// The 4 GiB the format's plain (non-zip64) sizes and offsets hold; `max_bytes` is capped below it.
const PLAIN_LIMIT: i64 = 0xffff_ffff;
const PLAIN_ENTRIES: u64 = 0xffff;

fn dos_date_time(when: Date) -> ZipStamp {
    let year = when.get_full_year().clamp(1980, 2107);
    ZipStamp {
        time: ((when.get_hours() << 11) | (when.get_minutes() << 5) | (when.get_seconds() >> 1)) as u16,
        date: (((year - 1980) << 9) | ((when.get_month() + 1) << 5) | when.get_date()) as u16,
    }
}

fn finished() -> Error {
    Error::new("The zip is already finished.")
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
    /// The central directory so far.
    central: RefCell<Vec<u8>>,
    names: RefCell<HashSet<String>>,
    offset: Cell<i64>,
    entries: Cell<u64>,
    closed: Cell<bool>,
}
impl ZipFileWriter {
    /// Creates `path` (it must not exist).
    pub async fn create(path: &str, options: ZipFileWriterOptions) -> Result<ZipFileWriter> {
        let file = open_with_mode(path, "wx", 0o600).await?;
        Ok(ZipFileWriter {
            file,
            path: path.to_owned(),
            max_bytes: options.max_bytes.min(PLAIN_LIMIT - 1),
            stamp: dos_date_time(options.when.unwrap_or_else(Date::now)),
            central: RefCell::default(),
            names: RefCell::default(),
            offset: Cell::new(0),
            entries: Cell::new(0),
            closed: Cell::new(false),
        })
    }
    fn central_bytes(&self) -> i64 {
        self.central.borrow().len() as i64
    }
    /// Takes `name` for an entry; fails when an entry has it.
    fn claim(&self, name: &str) -> Result<()> {
        if !self.names.borrow_mut().insert(name.to_owned()) {
            return Err(Error::new(format!("The zip already holds \"{name}\".")));
        }
        Ok(())
    }
    /// Appends one file. `name` is its path in the zip (`a/b.txt`).
    pub async fn add(&self, name: &str, data: &[u8]) -> Result<()> {
        if self.closed.get() {
            return Err(finished());
        }
        self.claim(name)?;
        let deflated = if data.is_empty() { Vec::new() } else { zlib::deflate_raw(data.to_vec(), ZlibOptions::level(ZIP_DEFLATE_LEVEL)).await? };
        let offset = self.offset.get();
        let ZipEntryRecords { record, central } = zip_entry_records(name, data, &deflated, offset, self.stamp)?;
        let end = offset + record.len() as i64;
        // The end records are counted too: the finished file never passes the limit.
        if end + self.central_bytes() + central.len() as i64 + END_RECORDS_MAX > self.max_bytes {
            return Err(ZipTooLargeError { max_bytes: self.max_bytes }.into());
        }
        self.file.write(record, Some(offset)).await?;
        self.offset.set(end);
        self.central.borrow_mut().extend_from_slice(&central);
        self.entries.set(self.entries.get() + 1);
        Ok(())
    }
    /// Appends many files at once, in a worker thread (see the module header): read (a `Path`) and deflated several at a time, written in the
    /// order given. A `Path` gone meanwhile is skipped.
    pub async fn add_many(&self, items: Vec<ZipItem>) -> Result<()> {
        if self.closed.get() {
            return Err(finished());
        }
        for item in &items {
            self.claim(item.name())?;
        }
        if items.is_empty() {
            return Ok(());
        }
        let request = ZipPackRequest {
            path: self.path.clone(),
            offset: self.offset.get(),
            central_bytes: self.central_bytes(),
            max_bytes: self.max_bytes,
            stamp: self.stamp,
            level: ZIP_DEFLATE_LEVEL,
            items,
        };
        match ask_worker(start_ts_worker(zip_pack_worker), request, "zip").await? {
            ZipPackReply::Packed { offset, centrals, entries } => {
                self.offset.set(offset);
                self.central.borrow_mut().extend_from_slice(&centrals);
                self.entries.set(self.entries.get() + entries as u64);
                Ok(())
            }
            ZipPackReply::Failed { too_large: true, .. } => Err(ZipTooLargeError { max_bytes: self.max_bytes }.into()),
            ZipPackReply::Failed { error, .. } => Err(Error::new(error)),
        }
    }
    /// Writes the central directory and closes the file; answers its size.
    pub async fn finish(&self) -> Result<i64> {
        if self.closed.replace(true) {
            return Err(finished());
        }
        let written = self.write_end().await;
        self.file.close().await?;
        written
    }
    /// The central directory and the end records.
    async fn write_end(&self) -> Result<i64> {
        let directory_offset = self.offset.get();
        let entries = self.entries.get();
        let mut tail = self.central.take();
        let directory_len = tail.len() as u64;
        let zip64 = entries > PLAIN_ENTRIES;
        if zip64 {
            tail.u32(0x06064b50);
            tail.u64(44); // the size of the rest of this record
            tail.u16((3 << 8) | 45);
            tail.u16(45);
            tail.u32(0);
            tail.u32(0);
            tail.u64(entries);
            tail.u64(entries);
            tail.u64(directory_len);
            tail.u64(directory_offset as u64);
            // Its locator.
            tail.u32(0x07064b50);
            tail.u32(0);
            tail.u64(directory_offset as u64 + directory_len);
            tail.u32(1);
        }
        let plain_entries = entries.min(PLAIN_ENTRIES) as u16;
        tail.u32(0x06054b50);
        tail.u16(0);
        tail.u16(0);
        tail.u16(plain_entries);
        tail.u16(plain_entries);
        tail.u32(directory_len as u32);
        tail.u32(directory_offset as u32);
        tail.u16(0);
        let size = directory_offset + tail.len() as i64;
        self.file.write(tail, Some(directory_offset)).await?;
        self.offset.set(size);
        Ok(size)
    }
    /// Closes the file without finishing it (the caller removes it).
    pub async fn abort(&self) {
        if !self.closed.replace(true) {
            let _ = self.file.close().await;
        }
    }
}

/// The end of central directory record, with the zip64 record and locator.
pub const END_RECORDS_MAX: i64 = 22 + 56 + 20;

#[cfg(test)]
#[path = "zip_writer_test.rs"]
mod zip_writer_test;
