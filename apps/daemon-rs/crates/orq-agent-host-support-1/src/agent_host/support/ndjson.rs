//! Port of apps/daemon/src/agent-host/support/ndjson.ts
//!
//! NDJSON line framing (spec §3.1, §4.5 Codex transport, §9). Both directions live here so a replay test reads exactly what
//! the transport writes.
use rt::Result;
use rt::buffer::TextDecoder;
use rt::stream::Writable;
use serde::Serialize;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// Carries partial lines and UTF-8 across chunks, strips CRLF and a leading BOM. A single line longer than 8 MiB is abandoned;
/// the reader resyncs at the next newline.
pub struct NdjsonLineReader {
    buffer: RefCell<String>,
    at_start: Cell<bool>,
    decoder: RefCell<TextDecoder>,
    skipping: Cell<bool>,
}

impl Default for NdjsonLineReader {
    fn default() -> Self {
        NdjsonLineReader {
            buffer: RefCell::default(),
            at_start: Cell::new(true),
            decoder: RefCell::new(TextDecoder::new()),
            skipping: Cell::new(false),
        }
    }
}

impl NdjsonLineReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns the complete lines they produced, in order.
    pub fn push(&self, chunk: &[u8]) -> Vec<String> {
        let text = self.decoder.borrow_mut().decode_stream(chunk).unwrap_or_default();
        self.push_str(&text)
    }

    /// Feed text already decoded; returns the complete lines it produced, in order.
    pub fn push_str(&self, chunk: &str) -> Vec<String> {
        let _ = (chunk, &self.buffer, &self.at_start, &self.skipping);
        todo!()
    }

    /// Whatever is left when the stream ends. An unterminated final line is still a line; an empty tail yields nothing.
    pub fn flush(&self) -> Vec<String> {
        todo!()
    }
}

/// Parse one NDJSON line. Blank lines and `:` comments yield `None`.
pub fn parse_ndjson_line(line: &str) -> Result<Option<Value>> {
    let _ = line;
    todo!()
}

/// The minimum a sink must offer. A [`Writable`] is one; so is a test double.
pub trait NdjsonSink {
    /// False when the sink is full: write no more before `drain`.
    fn write(&self, chunk: &str) -> bool;
    /// `once("drain", listener)`.
    fn once_drain(&self, listener: Box<dyn Fn()>);
}

impl NdjsonSink for Writable {
    fn write(&self, chunk: &str) -> bool {
        Writable::write(self, chunk)
    }
    fn once_drain(&self, listener: Box<dyn Fn()>) {
        let _ = Writable::once_drain(self, listener);
    }
}

/// A backpressure-aware NDJSON writer.
///
/// `write()` never waits, but it honours `drain`: once the sink says it is full, later records queue in memory. Past the
/// 4 MiB queued-byte budget, records are **dropped**: an unbounded queue lets a slow consumer exhaust host memory.
pub struct NdjsonWriter {
    sink: Rc<dyn NdjsonSink>,
    queue: RefCell<VecDeque<String>>,
    queued_bytes: Cell<usize>,
    draining: Cell<bool>,
    closed: Cell<bool>,
}

impl NdjsonWriter {
    pub fn new(sink: Rc<dyn NdjsonSink>) -> Rc<Self> {
        Rc::new(NdjsonWriter {
            sink,
            queue: RefCell::default(),
            queued_bytes: Cell::new(0),
            draining: Cell::new(false),
            closed: Cell::new(false),
        })
    }

    /// Serialise and enqueue one record. False when it was dropped: closed, over the budget, or not serialisable.
    pub fn write<T: Serialize + ?Sized>(self: &Rc<Self>, record: &T) -> bool {
        let _ = record;
        todo!()
    }

    /// Enqueue an already-serialised line (a `\n` is appended when missing).
    pub fn write_line(self: &Rc<Self>, line: &str) -> bool {
        let _ = (line, &self.sink, &self.draining);
        todo!()
    }

    /// Stop accepting records and forget the queue.
    pub fn close(&self) {
        self.closed.set(true);
        self.queue.borrow_mut().clear();
        self.queued_bytes.set(0);
    }
}
