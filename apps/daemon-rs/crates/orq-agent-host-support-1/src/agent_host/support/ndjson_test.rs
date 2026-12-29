//! Port of apps/daemon/src/agent-host/support/ndjson.test.ts
use super::*;
use rt::events::Emitter;
use serde_json::json;

/// "line reader carries a remainder across chunk boundaries"
#[test]
fn line_reader_carries_a_remainder_across_chunk_boundaries() {
    let reader = NdjsonLineReader::new();
    assert!(reader.push_str(r#"{"a":"#).is_empty());
    assert_eq!(reader.push_str("1}\n{\"b\":2}\n"), [r#"{"a":1}"#, r#"{"b":2}"#]);
    assert!(reader.flush().is_empty());
}

/// "line reader strips CRLF and never emits a phantom blank line on a split CRLF"
#[test]
fn line_reader_strips_crlf_split_or_not() {
    let reader = NdjsonLineReader::new();
    // The chunk ends on the CR of a CRLF.
    assert!(reader.push_str("one\r").is_empty());
    assert_eq!(reader.push_str("\ntwo\r\n"), ["one", "two"]);
    assert!(reader.flush().is_empty());
}

/// "line reader strips a leading BOM exactly once"
#[test]
fn line_reader_strips_a_leading_bom_exactly_once() {
    let reader = NdjsonLineReader::new();
    assert_eq!(reader.push_str("\u{FEFF}{\"a\":1}\n\u{FEFF}tail\n"), ["{\"a\":1}", "\u{FEFF}tail"]);
}

/// "line reader flushes an unterminated final line"
#[test]
fn line_reader_flushes_an_unterminated_final_line() {
    let reader = NdjsonLineReader::new();
    assert_eq!(reader.push_str("a\nb"), ["a"]);
    assert_eq!(reader.flush(), ["b"]);
    assert!(reader.flush().is_empty());
}

/// "line reader decodes a multi-byte codepoint split across chunks"
#[test]
fn line_reader_decodes_a_codepoint_split_across_chunks() {
    let reader = NdjsonLineReader::new();
    let bytes = "é\n".as_bytes();
    assert!(reader.push(&bytes[..1]).is_empty());
    assert_eq!(reader.push(&bytes[1..]), ["é"]);
}

/// "line reader discards an overlong partial line until the next newline"
#[test]
fn line_reader_discards_an_overlong_partial_line() {
    let reader = NdjsonLineReader::new();
    let chunk = "x".repeat(8 * 1024 * 1024 + 1);
    assert!(reader.push_str(&chunk).is_empty());
    assert!(reader.push_str(&chunk).is_empty());
    assert_eq!(reader.push_str("tail\nnext\n"), ["next"]);
    assert!(reader.flush().is_empty());
}

/// "parseNdjsonLine skips blanks and comments"
#[test]
fn parse_ndjson_line_skips_blanks_and_comments() {
    assert_eq!(parse_ndjson_line("").unwrap(), None);
    assert_eq!(parse_ndjson_line("   ").unwrap(), None);
    assert_eq!(parse_ndjson_line(":hb").unwrap(), None);
    assert_eq!(parse_ndjson_line(r#" {"a":1} "#).unwrap(), Some(json!({ "a": 1 })));
}

/// A sink that reports "full" until `release()` emits drain, like a real socket.
struct FakeSink {
    written: RefCell<Vec<String>>,
    accepting: Cell<bool>,
    drain: Emitter<()>,
}

impl FakeSink {
    fn new() -> Rc<Self> {
        Rc::new(FakeSink { written: RefCell::default(), accepting: Cell::new(true), drain: Emitter::new() })
    }
    fn release(&self) {
        self.accepting.set(true);
        self.drain.emit(&());
    }
    fn written(&self) -> Vec<String> {
        self.written.borrow().clone()
    }
}

impl NdjsonSink for FakeSink {
    fn write(&self, chunk: &str) -> bool {
        self.written.borrow_mut().push(chunk.to_owned());
        self.accepting.get()
    }
    fn once_drain(&self, listener: Box<dyn Fn()>) {
        let _ = self.drain.once(move |()| listener());
    }
}

/// "writer queues behind backpressure and flushes in order on drain"
#[test]
fn writer_queues_behind_backpressure_and_flushes_in_order() {
    let sink = FakeSink::new();
    let writer = NdjsonWriter::new(sink.clone());

    sink.accepting.set(false);
    writer.write_line(r#"{"n":1}"#); // goes straight through, the sink then says full

    writer.write_line(r#"{"n":2}"#);
    writer.write_line(r#"{"n":3}"#);
    assert_eq!(sink.written(), ["{\"n\":1}\n"]);

    sink.release();
    assert_eq!(sink.written(), ["{\"n\":1}\n", "{\"n\":2}\n", "{\"n\":3}\n"]);
}

/// "writer drops rather than growing past the queue budget"
#[test]
fn writer_drops_rather_than_growing_past_the_queue_budget() {
    let sink = FakeSink::new();
    // One 3 MiB record fits; a second exceeds the 4 MiB queue budget.
    let writer = NdjsonWriter::new(sink.clone());

    sink.accepting.set(false);
    writer.write_line(r#"{"a":1}"#);
    let big = "x".repeat(3 * 1024 * 1024);
    assert!(writer.write_line(&big));
    assert!(!writer.write_line(&big), "second queued record drops");
}

/// "writer appends the newline only when missing"
#[test]
fn writer_appends_the_newline_only_when_missing() {
    let sink = FakeSink::new();
    let writer = NdjsonWriter::new(sink.clone());
    writer.write_line(r#"{"a":1}"#);
    writer.write_line("{\"b\":2}\n");
    assert_eq!(sink.written(), ["{\"a\":1}\n", "{\"b\":2}\n"]);
}
