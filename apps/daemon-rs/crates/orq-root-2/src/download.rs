//! Port of apps/daemon/src/download.ts: the download responses shared by /api/fs/download and the storage download route: a
//! file streamed as-is, or a folder zipped on the fly by a host tool and streamed.
use crate::zip::spawn_dir_zip;
use fastify::{Payload, Reply, Request};
use rt::fs::ReadStreamOptions;
use rt::process::SIGTERM;
use rt::uri::encode_uri_component;
use rt::num;
use std::future::Future;

/// Build a `Content-Disposition: attachment` value. The ASCII `filename=""` form is a fallback with control, quote, backslash
/// and non-ASCII characters replaced by "_"; the RFC 5987 `filename*=UTF-8''` form carries the real name.
pub fn content_disposition(name: &str) -> String {
    // One "_" per UTF-16 unit, as the TS daemon's replace gave: a character outside the BMP makes two.
    let replaced = |c: char| !matches!(c, ' '..='~') || matches!(c, '"' | '\\');
    let ascii: String = name.chars().map(|c| if replaced(c) { "_".repeat(c.len_utf16()) } else { c.to_string() }).collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{}", encode_uri_component(name))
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

enum Requested {
    /// The whole file: no header, a syntax this doesn't serve (several ranges), or an empty file.
    Whole,
    Range(ByteRange),
    /// Wholly past the end.
    Unsatisfiable,
}
/// The single byte range a `Range` header asks of a file of `size` bytes (RFC 9110 §14.1.2: `bytes=a-b`, `bytes=a-`, `bytes=-n`).
fn requested_range(header: Option<&str>, size: i64) -> Requested {
    let Some(header) = header.filter(|_| size != 0) else { return Requested::Whole };
    let Some(m) = rt::re!(r"^\s*bytes\s*=\s*(\d*)\s*-\s*(\d*)\s*$", "i").exec(header) else { return Requested::Whole };
    // As doubles: any number of digits is a number here.
    let (first, last, size) = (m.str(1), m.str(2), size as f64);
    let range = |start: f64, end: f64| Requested::Range(ByteRange { start: start as i64, end: end as i64 });
    match (first.is_empty(), last.is_empty()) {
        (true, true) => Requested::Whole,
        (true, false) => {
            let suffix = num::number(last);
            if suffix == 0.0 { Requested::Unsatisfiable } else { range(num::max(0.0, size - suffix), size - 1.0) }
        }
        (false, open_ended) => {
            let start = num::number(first);
            let end = if open_ended { size - 1.0 } else { num::number(last) };
            if !open_ended && end < start {
                Requested::Whole
            } else if start >= size {
                Requested::Unsatisfiable
            } else {
                range(start, num::min(end, size - 1.0))
            }
        }
    }
}

/// Audio and video go out under their own type, so a player (Safari's in particular) streams them from the download URL;
/// everything else stays opaque.
fn download_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext).to_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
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
    let range = match requested_range(range_header, size) {
        Requested::Unsatisfiable => {
            return reply.code(416).header("Content-Range", format!("bytes */{size}")).header("Accept-Ranges", "bytes").send(());
        }
        Requested::Whole => None,
        Requested::Range(range) => Some(range),
    };
    let sent = range.unwrap_or(ByteRange { start: 0, end: size - 1 });
    let length = sent.end - sent.start + 1;
    let body = if length > 0 { open(sent).await?.into() } else { Payload::from(Vec::<u8>::new()) };
    if let Some(range) = range {
        reply.code(206).header("Content-Range", format!("bytes {}-{}/{size}", range.start, range.end));
    }
    reply
        .header("Accept-Ranges", "bytes")
        .header("Content-Disposition", content_disposition(name))
        .header("Content-Length", length.to_string())
        .header("X-Content-Type-Options", "nosniff")
        .type_(download_type(name))
        .send(body)
}

/// Zip `abs_dir` with a host tool and stream it as `<name>.zip`, hijacking the reply (the response is chunked: the size is
/// unknown up front). False, with nothing sent, when no zip tool is on PATH, for the caller to answer in its own error shape;
/// `Err` for what `spawn` throws. Nothing is zipped for a client that is already gone.
pub fn send_folder_zip(request: &Request, reply: &Reply, abs_dir: &str, name: &str) -> rt::Result<bool> {
    // The client can hang up during the caller's waits: its "close" then fired before the listener below, and the tool would stay
    // blocked on its full output pipe.
    if request.raw().destroyed() {
        reply.hijack();
        return Ok(true);
    }
    let Some(child) = spawn_dir_zip(abs_dir)? else { return Ok(false) };
    reply.hijack();
    let raw = reply.raw();
    raw.write_head(
        200,
        [
            ("content-type", "application/zip"),
            ("content-disposition", content_disposition(&format!("{name}.zip")).as_str()),
            ("x-content-type-options", "nosniff"),
            ("cache-control", "no-cache"),
        ],
    )?;
    // Drain stderr so a chatty tool (zip warns on e.g. empty dirs) can't block on a full pipe.
    child.stdout().pipe_no_end(raw);
    child.stderr().resume();
    let response = raw.clone();
    child.on_error(move |_| response.destroy());
    // Only exit code 0 ends the response: a tool that failed (e.g. an unreadable file) or was killed wrote an incomplete zip, so
    // the transfer must fail visibly instead of ending as a complete 200.
    let response = raw.clone();
    child.on_close(move |code, _| {
        if code == Some(0) {
            response.end();
        } else {
            response.destroy();
        }
    });
    request.raw().on_close(move || _ = child.kill(SIGTERM));
    Ok(true)
}

#[cfg(test)]
#[path = "download_test.rs"]
mod download_test;
