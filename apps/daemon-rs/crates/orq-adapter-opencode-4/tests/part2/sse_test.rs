//! Port of apps/daemon/src/agent-host/adapters/opencode/sse.test.ts
//!
//! `read_sse_frames` protocol tests (spec §9). The committed fixtures store already-decoded frames, so the replay harness never exercises
//! this parser: multi-line `data:`, `:`-comment keep-alives, CRLF and chunk boundaries landing mid-frame are checked here.
use orq_adapter_opencode_4::agent_host::adapters::opencode::sse::{SseFrame, read_sse_frames};
use rt::fetch::{ReadableStream, UnderlyingSource};
use std::cell::Cell;
use std::rc::Rc;

fn stream_of(chunks: &[&str]) -> (ReadableStream, Rc<Cell<bool>>) {
    let cancelled = Rc::new(Cell::new(false));
    let (chunks, index): (Vec<String>, _) = (chunks.iter().map(|chunk| (*chunk).to_owned()).collect(), Cell::new(0));
    let flag = cancelled.clone();
    let source = UnderlyingSource::new()
        .pull(move |controller| match chunks.get(index.get()) {
            None => controller.close(),
            Some(chunk) => {
                index.set(index.get() + 1);
                controller.enqueue(chunk.clone())
            }
        })
        .cancel(move |_| flag.set(true));
    (ReadableStream::new(source), cancelled)
}

async fn frames_from(chunks: &[&str]) -> Vec<SseFrame> {
    let mut frames = read_sse_frames(Some(stream_of(chunks).0));
    let mut out = vec![];
    while let Some(frame) = frames.next().await.unwrap() {
        out.push(frame);
    }
    out
}

async fn data_from(chunks: &[&str]) -> Vec<String> {
    frames_from(chunks).await.into_iter().map(|frame| frame.data).collect()
}

/// a frame split across chunk boundaries is reassembled
#[rt::test]
async fn split_frame_is_reassembled() {
    // The boundary lands mid-field, mid-value and mid-terminator in turn.
    assert_eq!(data_from(&["da", "ta: hel", "lo wor", "ld\n", "\n"]).await, ["hello world"]);
}

/// multi-line data is joined with newlines, per the SSE spec
#[rt::test]
async fn multi_line_data_is_joined() {
    assert_eq!(data_from(&["data: line one\ndata: line two\ndata: line three\n\n"]).await, ["line one\nline two\nline three"]);
}

/// `:`-comment keep-alives produce no frame and do not break the next one
#[rt::test]
async fn comment_keep_alives_produce_no_frame() {
    assert_eq!(data_from(&[": keep-alive\n\n", "data: real\n\n"]).await, ["real"]);
}

/// CRLF line endings decode the same as LF
#[rt::test]
async fn crlf_decodes_as_lf() {
    let frames = frames_from(&["event: ping\r\ndata: payload\r\n\r\n"]).await;
    assert_eq!(frames[0].data, "payload");
    assert_eq!(frames[0].event.as_deref(), Some("ping"));
}

/// one leading space after the colon is stripped, further ones are data
#[rt::test]
async fn one_leading_space_is_stripped() {
    assert_eq!(data_from(&["data:  two spaces\n\n"]).await, [" two spaces"]);
}

/// a field with no colon, and unknown fields, are ignored
#[rt::test]
async fn unknown_fields_are_ignored() {
    assert_eq!(data_from(&["retry: 5000\nfoo\ndata: kept\n\n"]).await, ["kept"]);
}

/// a blank line with no data emits nothing
#[rt::test]
async fn blank_line_without_data_emits_nothing() {
    assert_eq!(frames_from(&["\n\n", "event: lonely\n\n"]).await, []);
}

/// an unterminated trailing frame is NOT emitted until its blank line
#[rt::test]
async fn unterminated_frame_waits_for_its_blank_line() {
    assert_eq!(frames_from(&["data: pending\n"]).await, []);
    assert_eq!(data_from(&["data: pending\n", "\n"]).await, ["pending"]);
}

/// a BOM is stripped once, at the start of the STREAM
#[rt::test]
async fn bom_is_stripped_once() {
    assert_eq!(data_from(&["\u{FEFF}data: first\n\n", "\u{FEFF}data: second\n\n"]).await, ["first"]);
}

/// a BOM mid-stream is preserved verbatim in the data
#[rt::test]
async fn bom_mid_stream_is_preserved() {
    assert_eq!(data_from(&["data: first\n\n", "data: \u{FEFF}bom-inside\n\n"]).await, ["first", "\u{FEFF}bom-inside"]);
}

/// readSseFrames yields every frame and ends at EOF
#[rt::test]
async fn yields_every_frame_and_ends_at_eof() {
    assert_eq!(data_from(&["data: a\n\n", "data: b\n\n"]).await, ["a", "b"]);
}

/// readSseFrames CANCELS the body when the consumer breaks out
#[rt::test]
async fn cancels_the_body_when_the_consumer_breaks_out() {
    let (body, cancelled) = stream_of(&["data: a\n\n", "data: b\n\n", "data: c\n\n"]);
    let mut frames = read_sse_frames(Some(body));
    assert_eq!(frames.next().await.unwrap().unwrap().data, "a");
    frames.return_().await;
    assert!(cancelled.get());
}

/// readSseFrames on a null body ends immediately
#[rt::test]
async fn null_body_ends_immediately() {
    assert_eq!(read_sse_frames(None).next().await.unwrap(), None);
}
