//! Port of apps/daemon/src/download.ts: the download responses shared by /api/fs/download and the storage download route: a
//! file streamed as-is, or a folder zipped on the fly by a host tool and streamed.
use fastify::{Payload, Reply, Request};
use rt::fs::ReadStreamOptions;
use std::future::Future;

/// Build a `Content-Disposition: attachment` value. The ASCII `filename=""` form is a fallback with control, quote, backslash
/// and non-ASCII characters replaced by "_"; the RFC 5987 `filename*=UTF-8''` form carries the real name.
pub fn content_disposition(name: &str) -> String {
    todo!()
}

/// Inclusive byte offsets of a file to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub start: i64,
    pub end: i64,
}
/// TS passes the range itself as `createReadStream`'s options.
impl From<ByteRange> for ReadStreamOptions {
    fn from(range: ByteRange) -> Self {
        Self { start: Some(range.start), end: Some(range.end), ..Default::default() }
    }
}

/// Stream a file's bytes as an attachment: the whole file, or the one byte range `range_header` asks for (206; 416 when it lies
/// past the end). The handler returns the result. `size` (from the stat) bounds the body: `open` is asked for exactly the bytes
/// sent and not called for an empty body, so a file that grew since never sends more than the Content-Length promised.
///
/// `open` gives a `Readable`, a `ReadStream` or anything else a payload can be. It runs before any header is set, so a caller can
/// answer its failure (the `Err` here) with its own error.
pub async fn send_file_download<F, S>(
    reply: &Reply,
    range_header: Option<&str>,
    name: &str,
    size: i64,
    open: impl FnOnce(ByteRange) -> F,
) -> rt::Result<Payload>
where
    F: Future<Output = rt::Result<S>>,
    S: Into<Payload>,
{
    todo!()
}

/// Zip `abs_dir` with a host tool and stream it as `<name>.zip`, hijacking the reply (the response is chunked: the size is
/// unknown up front). False, with nothing sent, when no zip tool is on PATH, for the caller to answer in its own error shape;
/// `Err` for what `spawn` throws.
pub fn send_folder_zip(request: &Request, reply: &Reply, abs_dir: &str, name: &str) -> rt::Result<bool> {
    todo!()
}
