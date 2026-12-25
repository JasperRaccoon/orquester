//! `yauzl` 3.4.0 (MIT, Josh Wolfe): reads zip files, entry by entry, with its checks and its error text.
//!
//! ```ignore
//! // const zip = await yauzl.openPromise(file, { lazyEntries: true }); for await (const entry of zip.eachEntry()) …
//! let zip = zip_js::open(&file, Options::default()).await?;
//! let mut entries = zip.each_entry()?;
//! while let Some(entry) = entries.next().await? {
//!     let mut data = zip.open_read_stream(&entry, ReadStreamOptions::default()).await?;
//!     while let Some(chunk) = data.next().await { let chunk = chunk?; … } // futures::StreamExt
//! }
//! ```
//!
//! Always lazy: an eager `on("entry")` user loops over `each_entry()` instead. A file's descriptor closes
//! once the `ZipFile` is closed (or dropped) and its read streams are gone.
use bytes::Bytes;
use futures::stream::StreamExt;
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

mod reader;
pub use reader::{RandomAccessReader, ReadStream};
use reader::{BufferReader, FileReader, Shared, counted, holding};

/// `yauzl.Options`; `lazyEntries` is always true.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Close the zip at the end of the entries and after an error (always off for `from_buffer`).
    pub auto_close: bool,
    /// Decode names and comments, and validate names. When off `file_name` and `file_comment` stay empty:
    /// read `file_name_raw` and `file_comment_raw`.
    pub decode_strings: bool,
    /// Check each entry's declared sizes, and the bytes it inflates to.
    pub validate_entry_sizes: bool,
    /// Refuse backslashes in names instead of reading them as `/`.
    pub strict_file_names: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self { auto_close: true, decode_strings: true, validate_entry_sizes: true, strict_file_names: false }
    }
}

/// One extra field of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraField {
    pub id: u16,
    pub data: Bytes,
}

/// One central directory record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub version_made_by: u16,
    pub version_needed_to_extract: u16,
    pub general_purpose_bit_flag: u16,
    pub compression_method: u16,
    pub last_mod_file_time: u16,
    pub last_mod_file_date: u16,
    pub crc32: u32,
    /// After zip64.
    pub compressed_size: u64,
    /// After zip64.
    pub uncompressed_size: u64,
    pub file_name_length: u16,
    pub extra_field_length: u16,
    pub file_comment_length: u16,
    pub internal_file_attributes: u16,
    /// Unix mode: `external_file_attributes >> 16`.
    pub external_file_attributes: u32,
    /// After zip64.
    pub relative_offset_of_local_header: u64,
    pub file_name_raw: Bytes,
    pub extra_field_raw: Bytes,
    pub file_comment_raw: Bytes,
    pub extra_fields: Vec<ExtraField>,
    /// Decoded and validated: relative, no `..`; `\` read as `/`. Ends with `/` for a directory.
    pub file_name: String,
    /// `fileComment` and `comment`.
    pub file_comment: String,
}

/// Which clock a zip's DOS time is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Timezone {
    #[default]
    Local,
    Utc,
}

impl Entry {
    pub fn is_encrypted(&self) -> bool {
        self.general_purpose_bit_flag & 0x1 != 0
    }
    pub fn is_compressed(&self) -> bool {
        self.compression_method == 8
    }
    /// Not encrypted, and stored or deflated.
    pub fn can_decode_file_data(&self) -> bool {
        !self.is_encrypted() && matches!(self.compression_method, 0 | 8)
    }
    /// `getLastModDate()`, in ms since the epoch: the UT or NTFS extra field, else the DOS time in local time.
    pub fn get_last_mod_date(&self) -> f64 {
        for field in &self.extra_fields {
            let data = &field.data;
            if field.id == 0x5455 {
                if data.len() >= 5 && data[0] & 1 != 0 {
                    return u32_le(data, 1) as i32 as f64 * 1000.0;
                }
            } else if field.id == 0x000a && data.len() == 32 && u16_le(data, 4) == 1 && u16_le(data, 6) == 24 {
                let ticks = u32_le(data, 8) as f64 + 4294967296.0 * (u32_le(data, 12) as i32 as f64);
                return (ticks / 10000.0 - 11644473600000.0).trunc();
            }
        }
        self.get_last_mod_dos_date(Timezone::Local)
    }
    /// `getLastModDate({ forceDosFormat: true, timezone })`.
    pub fn get_last_mod_dos_date(&self, timezone: Timezone) -> f64 {
        dos_date_time_to_date(self.last_mod_file_date, self.last_mod_file_time, timezone)
    }
}

/// A local file header, as `read_local_file_header` finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalFileHeader {
    pub file_data_start: u64,
    pub version_needed_to_extract: u16,
    pub general_purpose_bit_flag: u16,
    pub compression_method: u16,
    pub last_mod_file_time: u16,
    pub last_mod_file_date: u16,
    pub crc32: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub file_name_length: u16,
    pub extra_field_length: u16,
    pub file_name: Bytes,
    pub extra_field: Bytes,
}

/// `openReadStream`'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadStreamOptions {
    /// `Some(false)`: the data as stored in the file, neither inflated nor decrypted.
    pub decode_file_data: Option<bool>,
    /// Superseded by `decode_file_data`; only `Some(false)` is valid, on an encrypted entry.
    pub decrypt: Option<bool>,
    /// Superseded by `decode_file_data`; only valid on a compressed entry.
    pub decompress: Option<bool>,
    /// First byte of the stored data to read (raw data only).
    pub start: Option<u64>,
    /// End (exclusive) of the stored data to read (raw data only).
    pub end: Option<u64>,
}

/// An open zip file: a shared handle, cheap to clone.
#[derive(Clone)]
pub struct ZipFile(Rc<Inner>);
struct Inner {
    reader: RefCell<Option<Rc<Shared>>>,
    /// Still read from after `close()`, as yauzl does with a buffer.
    in_memory: bool,
    options: Options,
    file_size: u64,
    entry_count: u64,
    comment: String,
    comment_raw: Bytes,
    cursor: Cell<u64>,
    entries_read: Cell<u64>,
    open: Cell<bool>,
    failed: RefCell<Option<Error>>,
    iterated: Cell<bool>,
}

/// `openPromise(path, options)`.
pub async fn open(path: &str, options: Options) -> Result<ZipFile> {
    let (reader, size) = FileReader::open(path).await?;
    open_reader(Box::new(reader), size, options, false).await
}
/// `fromFdPromise(fd, options)`: the file is owned from here on. yauzl's own `autoClose` default here is off.
pub async fn from_file(file: std::fs::File, options: Options) -> Result<ZipFile> {
    let (reader, size) = FileReader::with_size(file)?;
    open_reader(Box::new(reader), size, options, false).await
}
/// `fromBufferPromise(buffer, options)`.
pub async fn from_buffer(buffer: impl Into<Bytes>, options: Options) -> Result<ZipFile> {
    let buffer = buffer.into();
    let size = buffer.len() as u64;
    open_reader(Box::new(BufferReader(buffer)), size, Options { auto_close: false, ..options }, true).await
}
/// `fromRandomAccessReaderPromise(reader, totalSize, options)`.
pub async fn from_random_access_reader(reader: impl RandomAccessReader + 'static, total_size: u64, options: Options) -> Result<ZipFile> {
    if total_size > (1 << 53) - 1 {
        return Err(Error::new(
            "zip file too large. only file sizes up to 2^52 are supported due to JavaScript's Number type being an IEEE 754 double.",
        ));
    }
    open_reader(Box::new(reader), total_size, options, false).await
}

async fn open_reader(reader: Box<dyn RandomAccessReader>, total_size: u64, options: Options, in_memory: bool) -> Result<ZipFile> {
    const EOCDR: usize = 22;
    const ZIP64_LOCATOR: usize = 20;
    let reader = Rc::new(Shared(reader));
    // The end record is searched backwards: its own variable-length comment comes after it.
    let size = total_size.min((ZIP64_LOCATOR + EOCDR + 0xffff) as u64);
    let buffer = read_exactly(&reader, total_size - size, size as usize).await?;
    let Some(at) = (0..(buffer.len() + 1).saturating_sub(EOCDR)).rev().find(|&i| u32_le(&buffer, i) == 0x06054b50) else {
        return Err(Error::new("End of central directory record signature not found. Either not a zip file, or file is truncated."));
    };
    let end = buffer.slice(at..);
    let mut disk = u32::from(u16_le(&end, 4));
    let mut entry_count = u64::from(u16_le(&end, 10));
    let mut directory = u64::from(u32_le(&end, 16));
    let comment_length = usize::from(u16_le(&end, 20));
    let expected = end.len() - EOCDR;
    if comment_length != expected {
        return Err(Error::new(format!(
            "Invalid comment length. Expected: {expected}. Found: {comment_length}. Are there extra bytes at the end of the file? Or is the end of central dir signature `PK☺☻` in the comment?"
        )));
    }
    let comment_raw = end.slice(EOCDR..);
    let comment = if options.decode_strings { decode(&comment_raw, false) } else { String::new() };
    if at >= ZIP64_LOCATOR && u32_le(&buffer, at - ZIP64_LOCATOR) == 0x07064b50 {
        let record = read_exactly(&reader, u64_le(&buffer, at - ZIP64_LOCATOR + 8), 56).await?;
        if u32_le(&record, 0) != 0x06064b50 {
            return Err(Error::new("invalid zip64 end of central directory record signature"));
        }
        disk = u32_le(&record, 16);
        entry_count = u64_le(&record, 32);
        directory = u64_le(&record, 48);
    }
    if disk != 0 {
        return Err(Error::new(format!("multi-disk zip files are not supported: found disk number: {disk}")));
    }
    Ok(ZipFile(Rc::new(Inner {
        reader: RefCell::new(Some(reader)),
        in_memory,
        options,
        file_size: total_size,
        entry_count,
        comment,
        comment_raw,
        cursor: Cell::new(directory),
        entries_read: Cell::new(0),
        open: Cell::new(true),
        failed: RefCell::default(),
        iterated: Cell::new(false),
    })))
}

/// `readAndAssertNoEof`.
async fn read_exactly(reader: &Shared, position: u64, length: usize) -> Result<Bytes> {
    if length == 0 {
        return Ok(Bytes::new());
    }
    let read = reader.0.read(position, length).await?;
    if read.len() < length { Err(Error::new("unexpected EOF")) } else { Ok(read.slice(..length)) }
}

impl ZipFile {
    /// Entries the central directory declares.
    pub fn entry_count(&self) -> u64 {
        self.0.entry_count
    }
    pub fn entries_read(&self) -> u64 {
        self.0.entries_read.get()
    }
    pub fn file_size(&self) -> u64 {
        self.0.file_size
    }
    /// The archive's comment (cp437); empty with `decode_strings: false`.
    pub fn comment(&self) -> &str {
        &self.0.comment
    }
    pub fn comment_raw(&self) -> &Bytes {
        &self.0.comment_raw
    }
    pub fn is_open(&self) -> bool {
        self.0.open.get()
    }
    /// No new read streams from here on; the ones already open finish. Safe to call twice.
    pub fn close(&self) {
        if self.0.open.replace(false) && !self.0.in_memory {
            let reader = self.0.reader.borrow_mut().take();
            drop(reader);
        }
    }

    fn reader(&self) -> Result<Rc<Shared>> {
        let reader = self.0.reader.borrow().clone();
        reader.ok_or_else(|| rt_core::error::system_error(libc::EBADF, "read", None, None))
    }

    /// `readEntry()`: the next entry, `None` after the last. An error is final: every later call repeats it.
    pub async fn read_entry(&self) -> Result<Option<Entry>> {
        if let Some(e) = &*self.0.failed.borrow() {
            return Err(e.clone());
        }
        if self.0.entries_read.get() == self.0.entry_count {
            if self.0.options.auto_close {
                self.close();
            }
            return Ok(None);
        }
        match self.next_entry().await {
            Ok(entry) => Ok(Some(entry)),
            Err(e) => {
                if self.0.options.auto_close {
                    self.close();
                }
                *self.0.failed.borrow_mut() = Some(e.clone());
                Err(e)
            }
        }
    }

    async fn next_entry(&self) -> Result<Entry> {
        let options = self.0.options;
        let reader = self.reader()?;
        let cursor = self.0.cursor.get();
        let b = read_exactly(&reader, cursor, 46).await?;
        let signature = u32_le(&b, 0);
        if signature != 0x02014b50 {
            return Err(Error::new(format!("invalid central directory file header signature: 0x{signature:x}")));
        }
        let mut entry = Entry {
            version_made_by: u16_le(&b, 4),
            version_needed_to_extract: u16_le(&b, 6),
            general_purpose_bit_flag: u16_le(&b, 8),
            compression_method: u16_le(&b, 10),
            last_mod_file_time: u16_le(&b, 12),
            last_mod_file_date: u16_le(&b, 14),
            crc32: u32_le(&b, 16),
            compressed_size: u32_le(&b, 20).into(),
            uncompressed_size: u32_le(&b, 24).into(),
            file_name_length: u16_le(&b, 28),
            extra_field_length: u16_le(&b, 30),
            file_comment_length: u16_le(&b, 32),
            internal_file_attributes: u16_le(&b, 36),
            external_file_attributes: u32_le(&b, 38),
            relative_offset_of_local_header: u32_le(&b, 42).into(),
            ..Entry::default()
        };
        if entry.general_purpose_bit_flag & 0x40 != 0 {
            return Err(Error::new("strong encryption is not supported"));
        }
        let (name, extra, comment) = (usize::from(entry.file_name_length), usize::from(entry.extra_field_length), usize::from(entry.file_comment_length));
        let strings = read_exactly(&reader, cursor.saturating_add(46), name + extra + comment).await?;
        entry.file_name_raw = strings.slice(..name);
        entry.extra_field_raw = strings.slice(name..name + extra);
        entry.file_comment_raw = strings.slice(name + extra..);
        entry.extra_fields = parse_extra_fields(&entry.extra_field_raw)?;
        if options.decode_strings {
            entry.file_comment = decode(&entry.file_comment_raw, entry.general_purpose_bit_flag & 0x800 != 0);
            entry.file_name = get_file_name_low_level(entry.general_purpose_bit_flag, &entry.file_name_raw, &entry.extra_fields, options.strict_file_names);
            if let Some(message) = validate_file_name(&entry.file_name) {
                return Err(Error::new(message));
            }
        }
        self.0.cursor.set(cursor.saturating_add(46 + strings.len() as u64));
        self.0.entries_read.set(self.0.entries_read.get() + 1);

        // Zip64: the extra field holds, in this order, only the values the header could not.
        if let Some(field) = entry.extra_fields.iter().find(|f| f.id == 0x0001) {
            let data = field.data.clone();
            let mut at = 0;
            for (value, what) in [
                (&mut entry.uncompressed_size, "uncompressed size"),
                (&mut entry.compressed_size, "compressed size"),
                (&mut entry.relative_offset_of_local_header, "relative header offset"),
            ] {
                if *value == 0xffffffff {
                    if at + 8 > data.len() {
                        return Err(Error::new(format!("zip64 extended information extra field does not include {what}")));
                    }
                    *value = u64_le(&data, at);
                    at += 8;
                }
            }
        }
        if options.validate_entry_sizes && entry.compression_method == 0 {
            // Traditional encryption prefixes the data with a 12 byte header.
            let expected = entry.uncompressed_size as f64 + if entry.is_encrypted() { 12.0 } else { 0.0 };
            if entry.compressed_size as f64 != expected {
                return Err(Error::new(format!(
                    "compressed/uncompressed size mismatch for stored file: {} != {}",
                    number(entry.compressed_size),
                    number(entry.uncompressed_size)
                )));
            }
        }
        Ok(entry)
    }

    /// `eachEntry()`: once per zip file.
    pub fn each_entry(&self) -> Result<EachEntry> {
        if self.0.iterated.replace(true) {
            return Err(Error::new("eachEntry() must only be called once per ZipFile"));
        }
        Ok(EachEntry { zip: self.clone(), done: false })
    }

    /// `openReadStream(entry, options)`: the entry's bytes, inflated. An encrypted entry is refused.
    pub async fn open_read_stream(&self, entry: &Entry, options: ReadStreamOptions) -> Result<ReadStream> {
        let ReadStreamOptions { decode_file_data, decrypt, decompress, start, end } = options;
        let fail = |message: &str| Err(Error::new(message));
        if decode_file_data == Some(false) {
            if decrypt.is_some() {
                return fail("cannot use options.decrypt when options.decodeFileData === false");
            }
            if decompress.is_some() {
                return fail("cannot use options.decompress when options.decodeFileData === false");
            }
        } else {
            if let Some(decrypt) = decrypt {
                if !entry.is_encrypted() {
                    return fail("options.decrypt can only be specified for encrypted entries. See also option decodeFileData.");
                }
                if decrypt {
                    return fail("invalid options.decrypt value: true");
                }
                if entry.is_compressed() && decompress != Some(false) {
                    return fail("entry is encrypted and compressed, and options.decompress !== false. See also option decodeFileData.");
                }
            }
            if decompress.is_some() && !entry.is_compressed() {
                return fail("options.decompress can only be specified for compressed entries. See also option decodeFileData.");
            }
        }
        let relative_start = start.unwrap_or(0);
        if relative_start > entry.compressed_size {
            return fail("options.start > entry.compressedSize");
        }
        let relative_end = end.unwrap_or(entry.compressed_size);
        if relative_end > entry.compressed_size {
            return fail("options.end > entry.compressedSize");
        }
        if relative_end < relative_start {
            return fail("options.end < options.start");
        }
        let raw = decode_file_data == Some(false)
            || ((entry.compression_method == 0 || entry.compression_method == 8 && decompress == Some(false))
                && (!entry.is_encrypted() || decrypt == Some(false)));
        if (start.is_some() || end.is_some()) && !raw {
            return fail("start/end range require options.decodeFileData === false for non-trivial encoded entries.");
        }
        if !self.is_open() {
            return fail("closed");
        }
        if entry.is_encrypted() && !raw && decrypt != Some(false) {
            return fail("entry is encrypted, and options.decodeFileData !== false");
        }
        let inflate = if raw {
            false
        } else if entry.compression_method == 8 {
            // An explicit `true` leaves the data deflated: yauzl's own quirk.
            decode_file_data != Some(true)
        } else {
            return Err(Error::new(format!("unsupported compression method: {}", entry.compression_method)));
        };
        let (file_data_start, _) = self.local_header(entry).await?;
        self.open_read_stream_low_level(file_data_start, entry.compressed_size, relative_start, relative_end, inflate, entry.uncompressed_size)
    }

    /// `openReadStreamLowLevel`: no header is read and nothing is validated but the inflated size.
    pub fn open_read_stream_low_level(
        &self,
        file_data_start: u64,
        _compressed_size: u64,
        relative_start: u64,
        relative_end: u64,
        decompress: bool,
        uncompressed_size: u64,
    ) -> Result<ReadStream> {
        let reader = self.reader()?;
        let stored = reader.0.create_read_stream(file_data_start.saturating_add(relative_start), file_data_start.saturating_add(relative_end));
        let stored = holding(reader, stored);
        if !decompress {
            return Ok(stored);
        }
        let inflated = rt_zlib::create_inflate_raw(Default::default())?.pipe(stored);
        Ok(if self.0.options.validate_entry_sizes { counted(inflated, uncompressed_size) } else { inflated })
    }

    /// Where the entry's data starts, and the 30 header bytes.
    async fn local_header(&self, entry: &Entry) -> Result<(u64, Bytes)> {
        let reader = self.reader()?;
        let at = entry.relative_offset_of_local_header;
        let b = read_exactly(&reader, at, 30).await?;
        let signature = u32_le(&b, 0);
        if signature != 0x04034b50 {
            return Err(Error::new(format!("invalid local file header signature: 0x{signature:x}")));
        }
        let start = at + 30 + u64::from(u16_le(&b, 26)) + u64::from(u16_le(&b, 28));
        if start as f64 + entry.compressed_size as f64 > self.0.file_size as f64 {
            return Err(Error::new(format!(
                "file data overflows file bounds: {} + {} > {}",
                number(start),
                number(entry.compressed_size),
                number(self.0.file_size)
            )));
        }
        Ok((start, b))
    }

    /// `readLocalFileHeader(entry, { minimal: true })`: where the entry's data starts.
    pub async fn read_file_data_start(&self, entry: &Entry) -> Result<u64> {
        Ok(self.local_header(entry).await?.0)
    }
    /// `readLocalFileHeader(entry)`.
    pub async fn read_local_file_header(&self, entry: &Entry) -> Result<LocalFileHeader> {
        let reader = self.reader()?;
        let (file_data_start, b) = self.local_header(entry).await?;
        let (name, extra) = (u16_le(&b, 26), u16_le(&b, 28));
        let strings = read_exactly(&reader, entry.relative_offset_of_local_header + 30, usize::from(name) + usize::from(extra)).await?;
        Ok(LocalFileHeader {
            file_data_start,
            version_needed_to_extract: u16_le(&b, 4),
            general_purpose_bit_flag: u16_le(&b, 6),
            compression_method: u16_le(&b, 8),
            last_mod_file_time: u16_le(&b, 10),
            last_mod_file_date: u16_le(&b, 12),
            crc32: u32_le(&b, 14),
            compressed_size: u32_le(&b, 18),
            uncompressed_size: u32_le(&b, 22),
            file_name_length: name,
            extra_field_length: extra,
            file_name: strings.slice(..usize::from(name)),
            extra_field: strings.slice(usize::from(name)..),
        })
    }
}

/// The `for await` of `eachEntry()`. Dropping it (a `break`) closes an `auto_close` zip, as the end and an error do.
pub struct EachEntry {
    zip: ZipFile,
    done: bool,
}
impl EachEntry {
    /// The next entry; `None` at the end.
    pub async fn next(&mut self) -> Result<Option<Entry>> {
        if self.done {
            return Ok(None);
        }
        let entry = self.zip.read_entry().await;
        self.done = !matches!(entry, Ok(Some(_)));
        entry
    }
}
impl Drop for EachEntry {
    fn drop(&mut self) {
        if self.zip.0.options.auto_close {
            self.zip.close();
        }
    }
}

/// `dosDateTimeToDate(date, time, timezone)`, in ms since the epoch.
pub fn dos_date_time_to_date(date: u16, time: u16, timezone: Timezone) -> f64 {
    let (date, time) = (i64::from(date), i64::from(time));
    let months = ((date >> 9 & 0x7f) + 1980) * 12 + (date >> 5 & 0xf) - 1;
    let days = node_tz::days_from_civil(months / 12, months % 12 + 1, 1) + (date & 0x1f) - 1;
    let ms = (((days * 24 + (time >> 11 & 0x1f)) * 60 + (time >> 5 & 0x3f)) * 60 + (time & 0x1f) * 2) * 1000;
    match timezone {
        Timezone::Local => node_tz::Zone::system().from_local_ms(ms) as f64,
        Timezone::Utc => ms as f64,
    }
}

/// `getFileNameLowLevel`: the Info-ZIP Unicode name if there is a valid one, else the header's.
pub fn get_file_name_low_level(general_purpose_bit_flag: u16, file_name: &[u8], extra_fields: &[ExtraField], strict_file_names: bool) -> String {
    let unicode = extra_fields
        .iter()
        .find(|f| f.id == 0x7075 && f.data.len() >= 6 && f.data[0] == 1 && u32_le(&f.data, 1) == rt_zlib::crc32(file_name))
        .map(|f| decode(&f.data[5..], true));
    let name = unicode.unwrap_or_else(|| decode(file_name, general_purpose_bit_flag & 0x800 != 0));
    if strict_file_names { name } else { name.replace('\\', "/") }
}

/// `validateFileName`: what is wrong with the name, or `None`.
pub fn validate_file_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    if name.contains('\\') {
        return Some(format!("invalid characters in fileName: {name}"));
    }
    if b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':') || b.first() == Some(&b'/') {
        return Some(format!("absolute path: {name}"));
    }
    if name.split('/').any(|part| part == "..") {
        return Some(format!("invalid relative path: {name}"));
    }
    None
}

/// `parseExtraFields`.
pub fn parse_extra_fields(buffer: &Bytes) -> Result<Vec<ExtraField>> {
    let mut fields = Vec::new();
    let mut at = 0;
    while at + 3 < buffer.len() {
        let start = at + 4;
        let end = start + usize::from(u16_le(buffer, at + 2));
        if end > buffer.len() {
            return Err(Error::new("extra field length exceeds extra field buffer size"));
        }
        fields.push(ExtraField { id: u16_le(buffer, at), data: buffer.slice(start..end) });
        at = end;
    }
    Ok(fields)
}

#[rustfmt::skip]
const CP437: [char; 256] = [
    '\u{0}', '☺', '☻', '♥', '♦', '♣', '♠', '•', '◘', '○', '◙', '♂', '♀', '♪', '♫', '☼',
    '►', '◄', '↕', '‼', '¶', '§', '▬', '↨', '↑', '↓', '→', '←', '∟', '↔', '▲', '▼',
    ' ', '!', '"', '#', '$', '%', '&', '\u{27}', '(', ')', '*', '+', ',', '-', '.', '/',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?',
    '@', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O',
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '[', '\u{5c}', ']', '^', '_',
    '`', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', '{', '|', '}', '~', '⌂',
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ',
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»',
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐',
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀',
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩',
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

fn decode(bytes: &[u8], utf8: bool) -> String {
    if utf8 { String::from_utf8_lossy(bytes).into_owned() } else { bytes.iter().map(|b| CP437[usize::from(*b)]).collect() }
}

// Offsets below are always inside a buffer whose length was checked; past the end reads as zero.
fn u16_le(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).and_then(|s| s.try_into().ok()).map(u16::from_le_bytes).unwrap_or_default()
}
fn u32_le(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).and_then(|s| s.try_into().ok()).map(u32::from_le_bytes).unwrap_or_default()
}
/// `readUInt64LE`: through a double, so above 2^53 it is the nearest one.
fn u64_le(b: &[u8], at: usize) -> u64 {
    (u32_le(b, at + 4) as f64 * 4294967296.0 + u32_le(b, at) as f64) as u64
}
/// `String(n)` of a JS number.
pub(crate) fn number(n: u64) -> String {
    ryu_js::Buffer::new().format(n as f64).to_string()
}
