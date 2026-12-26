//! Port of apps/daemon/src/agent-host/adapters/opencode/sse.ts
//!
//! Agent host: a minimal SSE reader for OpenCode's `GET /event`.
//!
//! `@opencode-ai/sdk` would bring its own; this is a small one against a stream whose every frame is a single `data:` line of JSON (verified
//! across all 14 captures in `apps/daemon/test/fixtures/opencode/`). Written to the spec rather than to the observed shape, so a future
//! multi-line `data:` or a comment keep-alive still decodes.
use rt::Result;
use rt::buffer::TextDecoder;
use rt::fetch::{ReadableStream, Reader};
use std::collections::VecDeque;

/// One decoded SSE frame. `event` is absent on OpenCode's stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

/// Incremental SSE parser. Feed decoded text; get back the frames it completed. Carries a remainder across chunk boundaries and tolerates
/// `\r\n`, a UTF-8 BOM and `:`-comment keep-alives.
#[derive(Default)]
struct SseParser {
    remainder: String,
    event: Option<String>,
    id: Option<String>,
    data: Vec<String>,
    /// A BOM is only a BOM at the very start of the STREAM: a later payload may legitimately start with U+FEFF.
    saw_first_chunk: bool,
}

impl SseParser {
    fn push(&mut self, chunk: &str) -> Vec<SseFrame> {
        todo!()
    }
}

/// The frames of one `text/event-stream` body: what [`read_sse_frames`] gives, TS's async generator.
///
/// Every exit that is NOT a clean end (the consumer breaking out, or an error while it handles a frame) has to cancel the body, or its socket
/// stays open while the pump opens the next `/event` stream: one leaked connection per reconnect. [`Self::return_`] does it and waits for it;
/// dropping this before its end cancels too, without the wait.
pub struct SseFrames {
    body: Option<ReadableStream>,
    /// Taken at the first [`Self::next`], as a generator's body starts at its first `next()`.
    reader: Option<Reader>,
    parser: SseParser,
    decoder: TextDecoder,
    /// Frames of the last chunk not given yet.
    ready: VecDeque<SseFrame>,
    /// Ended, failed or returned: nothing comes any more.
    done: bool,
}

impl SseFrames {
    /// The next frame; `None` once the body has ended. Fails once, when reading the body fails (an aborted fetch included), then ends.
    pub async fn next(&mut self) -> Result<Option<SseFrame>> {
        todo!()
    }

    /// The consumer wants no more (`break`, or an error it is about to raise): cancels the body and lets go of it. Never fails; nothing after
    /// the end.
    pub async fn return_(&mut self) {
        todo!()
    }
}

/// Read a `text/event-stream` response body as decoded frames. Ends when the body ends (the server went away, or the caller aborted the
/// fetch); `None` ends at once.
pub fn read_sse_frames(body: Option<ReadableStream>) -> SseFrames {
    SseFrames { body, reader: None, parser: SseParser::default(), decoder: TextDecoder::default(), ready: VecDeque::new(), done: false }
}
