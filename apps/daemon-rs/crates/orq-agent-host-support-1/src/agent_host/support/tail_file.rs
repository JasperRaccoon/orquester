//! Port of apps/daemon/src/agent-host/support/tail-file.ts
//!
//! An incremental, bounded tail of a file a provider child writes (spec §4.5 Claude, "background shells"):
//! - **only the appended bytes** are read;
//! - a multibyte character split across two reads is emitted once, whole;
//! - two caps, [`TAIL_MAX_READ_BYTES`] per read and [`TAIL_MAX_TOTAL_BYTES`] per shell. At the cap the tail returns ONE notice
//!   naming the file and then nothing;
//! - a read failure is terminal and is reported as text, never as an error: this runs from a timer inside the host.
use super::ndjson::NdjsonLineReader;
use rt::Promise;
use rt::string_decoder::StringDecoder;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// At most this many bytes leave the file per read.
pub const TAIL_MAX_READ_BYTES: i64 = 64 * 1024;
/// At most this many bytes are tailed per shell, ever.
pub const TAIL_MAX_TOTAL_BYTES: i64 = 1024 * 1024;

/// One [`FileTail::read`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTailRead {
    /// The newly appended text, or a notice. Empty when nothing was appended.
    pub text: String,
    /// True once the tail is finished: the cap was hit, or the file is unreadable.
    pub done: bool,
}

/// What a [`FileTail`] or a [`JsonlFileTail`] is made with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTailOptions {
    pub path: String,
}

/// A bounded tail of a text file.
pub struct FileTail {
    pub path: String,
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
        let _ = (&self.decoder, &self.offset, &self.done, &self.reading);
        todo!()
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

/// An incremental tail of a JSONL file a provider appends to: a Claude workflow agent's transcript (spec §4.5). Unlike
/// [`FileTail`] it has no total cap. A partial last line waits for its newline. A missing file is not an error: the CLI
/// creates it on the agent's first write. Never through a link.
pub struct JsonlFileTail {
    pub path: String,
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
        let _ = (&self.reader, &self.done, &self.in_flight);
        todo!()
    }
}
