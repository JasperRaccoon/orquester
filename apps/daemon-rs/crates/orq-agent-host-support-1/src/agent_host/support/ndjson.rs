//! Port of apps/daemon/src/agent-host/support/ndjson.ts
//!
//! NDJSON line framing (spec §3.1, §4.5 Codex transport, §9). Both directions live here so a replay test reads exactly what
//! the transport writes.
use rt::buffer::TextDecoder;
use rt::stream::Writable;
use rt::{Result, json, str16};
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// A single line longer than this (in UTF-16 units) is abandoned rather than buffered: a child that writes megabytes with no
/// newline would otherwise grow the buffer without limit.
const NDJSON_MAX_LINE_CHARS: usize = 8 * 1024 * 1024;
/// What [`NdjsonWriter`] queues behind a full sink, at most.
const NDJSON_MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;

/// Carries partial lines and UTF-8 across chunks, strips CRLF and a leading BOM. A line past 8 Mi characters is abandoned; the
/// reader resyncs at the next newline.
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
        if chunk.is_empty() {
            return Vec::new();
        }
        let mut buffer = self.buffer.borrow_mut();
        // What was left over holds no newline.
        let mut from = buffer.len();
        buffer.push_str(chunk);
        if self.at_start.replace(false) && buffer.starts_with('\u{FEFF}') {
            buffer.drain(..'\u{FEFF}'.len_utf8());
            from = 0;
        }

        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(newline) = buffer[from..].find('\n').map(|at| from + at) {
            // The tail of an abandoned line is dropped: the reader resyncs here.
            if !self.skipping.replace(false) {
                let line = &buffer[start..newline];
                lines.push(line.strip_suffix('\r').unwrap_or(line).to_owned());
            }
            start = newline + 1;
            from = start;
        }
        buffer.drain(..start);

        // Bytes first: they are never fewer than the units, which take a scan to count.
        if buffer.len() > NDJSON_MAX_LINE_CHARS && str16::len(&buffer) > NDJSON_MAX_LINE_CHARS {
            *buffer = String::new();
            self.skipping.set(true);
        }
        // A trailing lone "\r" may be the first half of a CRLF split across chunks: it stays in the buffer.
        lines
    }

    /// Whatever is left when the stream ends. An unterminated final line is still a line; an empty tail yields nothing.
    pub fn flush(&self) -> Vec<String> {
        let mut tail = self.buffer.take();
        if tail.ends_with('\r') {
            tail.pop();
        }
        self.at_start.set(false);
        let skipping = self.skipping.replace(false);
        if tail.is_empty() || skipping { Vec::new() } else { vec![tail] }
    }
}

/// Parse one NDJSON line. Blank lines and `:` comments yield `None`.
pub fn parse_ndjson_line(line: &str) -> Result<Option<Value>> {
    let trimmed = str16::trim(line);
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(None);
    }
    json::parse(trimmed).map(Some)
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
        if self.closed.get() {
            return false;
        }
        // A non-serialisable payload must not take the writer down.
        let Ok(mut line) = json::try_stringify(record, "") else { return false };
        line.push('\n');
        self.write_line(&line)
    }

    /// Enqueue an already-serialised line (a `\n` is appended when missing).
    pub fn write_line(self: &Rc<Self>, line: &str) -> bool {
        if self.closed.get() {
            return false;
        }
        let payload = if line.ends_with('\n') { Cow::Borrowed(line) } else { Cow::Owned(format!("{line}\n")) };
        if self.draining.get() {
            let queued = self.queued_bytes.get() + payload.len();
            if queued > NDJSON_MAX_QUEUED_BYTES {
                return false;
            }
            self.queue.borrow_mut().push_back(payload.into_owned());
            self.queued_bytes.set(queued);
            return true;
        }
        if !self.sink.write(&payload) {
            self.wait_for_drain();
        }
        true
    }

    fn wait_for_drain(self: &Rc<Self>) {
        self.draining.set(true);
        let writer = self.clone();
        self.sink.once_drain(Box::new(move || writer.on_drain()));
    }

    fn on_drain(self: &Rc<Self>) {
        self.draining.set(false);
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some(next) = next else { break };
            self.queued_bytes.set(self.queued_bytes.get().saturating_sub(next.len()));
            if !self.sink.write(&next) {
                self.wait_for_drain();
                return;
            }
        }
        self.queued_bytes.set(0);
    }

    /// Stop accepting records and forget the queue.
    pub fn close(&self) {
        self.closed.set(true);
        self.queue.borrow_mut().clear();
        self.queued_bytes.set(0);
    }
}

#[cfg(test)]
#[path = "ndjson_test.rs"]
mod ndjson_test;
