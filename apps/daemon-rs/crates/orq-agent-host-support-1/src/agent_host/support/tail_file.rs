//! Port of apps/daemon/src/agent-host/support/tail-file.ts
//!
//! An incremental, bounded tail of a file a provider child writes:
//! - **only the appended bytes** are read;
//! - a multibyte character split across two reads is emitted once, whole;
//! - two caps, [`TAIL_MAX_READ_BYTES`] per read and [`TAIL_MAX_TOTAL_BYTES`] per shell. At the cap the tail returns ONE notice
//!   naming the file and then nothing;
//! - a read failure is terminal and is reported as text, never as an error: this runs from a timer inside the host.
use super::ndjson::NdjsonLineReader;
use rt::fs::{self, constants};
use rt::promise::Deferred;
use rt::stream::Bytes;
use rt::string_decoder::StringDecoder;
use rt::{Error, LocalBoxFuture, Promise, Result, json, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// At most this many bytes leave the file per read.
pub const TAIL_MAX_READ_BYTES: i64 = 64 * 1024;
/// At most this many bytes are tailed per shell, ever.
pub const TAIL_MAX_TOTAL_BYTES: i64 = 1024 * 1024;

/// At most this many bytes leave a JSONL transcript per read.
const JSONL_TAIL_MAX_READ_BYTES: i64 = 256 * 1024;

/// One [`FileTail::read`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTailRead {
    /// The newly appended text, or a notice. Empty when nothing was appended.
    pub text: String,
    /// True once the tail is finished: the cap was hit, or the file is unreadable.
    pub done: bool,
}

/// What [`TailSource::read`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailChunk {
    /// Where `bytes` begins: the offset asked for, or 0 for a file that is shorter than that.
    pub start: i64,
    /// Empty when nothing was appended.
    pub bytes: Bytes,
}

/// What one [`TailSource::read`] asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TailReadOptions {
    pub offset: i64,
    pub limit: i64,
    /// False refuses a path that is a link.
    pub follow_link: bool,
}

/// The machine a tailed file is on.
pub trait TailSource {
    /// At most `limit` bytes from `offset` on, or from the file's start when it was truncated or replaced below `offset`. `None`: the machine is
    /// out of reach right now, which says nothing about the file. Fails when the file cannot be read.
    fn read(&self, path: &str, options: TailReadOptions) -> LocalBoxFuture<'static, Result<Option<TailChunk>>>;
}

/// The files of this machine.
struct HostTailSource;
impl TailSource for HostTailSource {
    fn read(&self, path: &str, options: TailReadOptions) -> LocalBoxFuture<'static, Result<Option<TailChunk>>> {
        let path = path.to_owned();
        Box::pin(async move {
            let link = if options.follow_link { 0 } else { constants::O_NOFOLLOW };
            let handle = fs::open(&path, constants::O_RDONLY | link).await?;
            let read = async {
                let size = handle.stat().await?.size;
                let start = if size < options.offset { 0 } else { options.offset };
                let length = (size - start).min(options.limit);
                if length <= 0 {
                    return Ok(Some(TailChunk { start, bytes: Bytes::new() }));
                }
                let bytes = handle.read_up_to(length as usize, Some(start)).await?;
                Ok(Some(TailChunk { start, bytes: bytes.into() }))
            }
            .await;
            // The read already produced its answer; a failing close is noise.
            let _ = handle.close().await;
            read
        })
    }
}

/// What a [`FileTail`] or a [`JsonlFileTail`] is made with.
#[derive(Clone, Default)]
pub struct FileTailOptions {
    pub path: String,
    /// Where the file is; default: this machine.
    pub source: Option<Rc<dyn TailSource>>,
}

/// A bounded tail of a text file.
pub struct FileTail {
    pub path: String,
    source: Rc<dyn TailSource>,
    decoder: RefCell<StringDecoder>,
    offset: Cell<i64>,
    consumed: Cell<i64>,
    done: Cell<bool>,
    /// The read in progress: the next one starts after it, from where it left off.
    reading: RefCell<Option<Promise<FileTailRead>>>,
}

impl FileTail {
    pub fn new(options: FileTailOptions) -> Rc<Self> {
        Rc::new(FileTail {
            path: options.path,
            source: options.source.unwrap_or_else(|| Rc::new(HostTailSource)),
            decoder: RefCell::new(StringDecoder::new()),
            offset: Cell::new(0),
            consumed: Cell::new(0),
            done: Cell::new(false),
            reading: RefCell::default(),
        })
    }

    /// Bytes taken out of the file so far: a drain loop's "did that do anything?".
    pub fn bytes_read(&self) -> i64 {
        self.consumed.get()
    }

    /// One bounded read, started now. A failure comes back as `done`. Reads are serialised: two started together (a poll and a
    /// drain) never emit the same bytes twice.
    pub fn read(self: &Rc<Self>) -> Promise<FileTailRead> {
        let settled = Deferred::new();
        let next = settled.promise();
        let previous = self.reading.replace(Some(next.clone()));
        let tail = self.clone();
        rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let read = tail.read_now().await;
            tail.reading.borrow_mut().take_if(|reading| reading.ptr_eq(&settled.promise()));
            settled.resolve(read);
        })
        .detach();
        next
    }

    async fn read_now(&self) -> FileTailRead {
        if self.done.get() {
            return FileTailRead { text: String::new(), done: true };
        }
        self.read_appended().await.unwrap_or_else(|error| {
            self.done.set(true);
            FileTailRead { text: self.error_notice(&error), done: true }
        })
    }

    async fn read_appended(&self) -> Result<FileTailRead> {
        let limit = TAIL_MAX_READ_BYTES.min(TAIL_MAX_TOTAL_BYTES - self.consumed.get());
        let options = TailReadOptions { offset: self.offset.get(), limit, follow_link: true };
        let Some(TailChunk { start, bytes }) = self.source.read(&self.path, options).await? else { return Ok(FileTailRead::default()) };
        if start < self.offset.get() {
            self.decoder.replace(StringDecoder::new());
        }
        self.offset.set(start + bytes.len() as i64);
        self.consumed.set(self.consumed.get() + bytes.len() as i64);
        let mut text = self.decoder.borrow_mut().write(&bytes);
        if self.consumed.get() >= TAIL_MAX_TOTAL_BYTES {
            self.done.set(true);
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&self.cap_notice());
        }
        Ok(FileTailRead { text, done: self.done.get() })
    }

    fn cap_notice(&self) -> String {
        let mib = TAIL_MAX_TOTAL_BYTES / (1024 * 1024);
        format!("[orquester] this shell has written more than {mib} MiB; the live tail stops here — the full output is at {}", self.path)
    }

    fn error_notice(&self, error: &Error) -> String {
        format!("[orquester] cannot read the shell's output file ({}): {}", error.code().unwrap_or("unknown"), self.path)
    }
}

/// Resolve a leading `~/` against the HOME the provider child was launched with (the managed account home, not the daemon
/// user's). `~user` is another account's home: returned unchanged, which makes the read fail honestly.
pub fn resolve_tilde_path(input: &str, home: &str) -> String {
    if home.is_empty() {
        return input.to_owned();
    }
    if input == "~" {
        return home.to_owned();
    }
    match input.strip_prefix("~/") {
        Some(rest) => rt::path::join(&[home, rest]),
        None => input.to_owned(),
    }
}

/// One [`JsonlFileTail::read`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsonlFileTailRead {
    /// The complete lines appended since the last read, parsed; a malformed line is skipped.
    pub records: Vec<Value>,
    /// True once the file is unreadable for any reason but "not written yet".
    pub done: bool,
}

/// An incremental tail of a JSONL file a provider appends to: a Claude workflow agent's transcript. Unlike
/// [`FileTail`] it has no total cap. A partial last line waits for its newline. A missing file is not an error: the CLI
/// creates it on the agent's first write. Never through a link.
pub struct JsonlFileTail {
    pub path: String,
    source: Rc<dyn TailSource>,
    offset: Cell<i64>,
    reader: RefCell<NdjsonLineReader>,
    done: Cell<bool>,
    /// The read under way: one at a time, so two can never share an offset.
    in_flight: RefCell<Option<Promise<JsonlFileTailRead>>>,
}

impl JsonlFileTail {
    pub fn new(options: FileTailOptions) -> Rc<Self> {
        Rc::new(JsonlFileTail {
            path: options.path,
            source: options.source.unwrap_or_else(|| Rc::new(HostTailSource)),
            offset: Cell::new(0),
            reader: RefCell::default(),
            done: Cell::new(false),
            in_flight: RefCell::default(),
        })
    }

    /// Bytes taken out of the file so far.
    pub fn bytes_read(&self) -> i64 {
        self.offset.get()
    }

    /// One bounded read, started now. A caller that gave up on a slow read and asks again gets THAT read's answer, so its
    /// records are never lost.
    pub fn read(self: &Rc<Self>) -> Promise<JsonlFileTailRead> {
        if let Some(in_flight) = self.in_flight.borrow().clone() {
            return in_flight;
        }
        let settled = Deferred::new();
        let next = settled.promise();
        self.in_flight.replace(Some(next.clone()));
        let tail = self.clone();
        rt::spawn(async move {
            let read = tail.read_once().await;
            tail.in_flight.take();
            settled.resolve(read);
        })
        .detach();
        next
    }

    async fn read_once(&self) -> JsonlFileTailRead {
        if self.done.get() {
            return JsonlFileTailRead { records: Vec::new(), done: true };
        }
        match self.read_records().await {
            Ok(records) => JsonlFileTailRead { records, done: false },
            Err(error) if error.code() == Some("ENOENT") => JsonlFileTailRead::default(),
            Err(_) => {
                self.done.set(true);
                JsonlFileTailRead { records: Vec::new(), done: true }
            }
        }
    }

    async fn read_records(&self) -> Result<Vec<Value>> {
        // Never through a link: the file is the CLI's own, in its own tree.
        let options = TailReadOptions { offset: self.offset.get(), limit: JSONL_TAIL_MAX_READ_BYTES, follow_link: false };
        let Some(TailChunk { start, bytes }) = self.source.read(&self.path, options).await? else { return Ok(Vec::new()) };
        if start < self.offset.get() {
            // Replaced under us: the caller skips records it already has.
            self.reader.replace(NdjsonLineReader::new());
        }
        self.offset.set(start + bytes.len() as i64);
        let lines = self.reader.borrow().push(&bytes);
        // A torn or foreign line is skipped: the rest of the file is still good.
        Ok(lines.iter().filter(|line| !str16::trim(line).is_empty()).filter_map(|line| json::parse(line).ok()).collect())
    }
}

#[cfg(test)]
#[path = "tail_file_test.rs"]
mod tail_file_test;
