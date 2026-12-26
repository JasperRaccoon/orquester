//! Port of apps/daemon/src/upload-stream.ts
//!
//! Raw-body upload plumbing shared by `POST /api/fs/upload` and `POST /api/sessions/:id/upload`.
//!
//! The file arrives as `application/octet-stream`, metadata rides the query string, and the body is streamed straight to disk: memory
//! stays flat whatever the size, and the only limit is the shared `MAX_UPLOAD_BYTES`, a disk/UX guard. The server's `bodyLimit` does not
//! apply to a stream parser, so the cap is enforced here twice: a declared Content-Length above it is refused before a byte is read, and
//! [`receive_upload`] counts what actually arrives.
use fastify::{Fastify, Payload, Reply};
use orq_api_5::api_pkg::MAX_UPLOAD_BYTES;
use rt::http::{HttpHeaders, IncomingMessage};
use rt::stream::Readable;
use rt::{Error, ErrorClass, Result};
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

/// The body exceeded `MAX_UPLOAD_BYTES`. The partial temp file is already gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadTooLargeError;
impl UploadTooLargeError {
    pub fn new() -> Self {
        Self
    }
}
impl ErrorClass for UploadTooLargeError {
    fn name(&self) -> Cow<'static, str> {
        "UploadTooLargeError".into()
    }
    fn message(&self) -> String {
        format!("File exceeds the {} MB upload limit.", MAX_UPLOAD_BYTES / (1024 * 1024))
    }
}

/// True for the cap refusal, bare or carried as the `cause` of the error something wrapped it in. The agent host client reports every
/// failed chat upload as `HostUnavailableError` and keeps what failed the body as its `cause`; an upload route must still answer the cap
/// 413, not tell the client to retry a host that is fine.
pub fn is_upload_too_large(error: &Error) -> bool {
    error.is::<UploadTooLargeError>() || error.cause().is_some_and(Error::is::<UploadTooLargeError>)
}

/// Let an (encapsulated) scope accept `application/octet-stream` and hand the route the raw request stream untouched: no buffering, no
/// body limit. Per scope rather than app-wide so every other route keeps answering 415 to a binary body instead of receiving a stream
/// where it expects JSON.
pub fn accept_raw_body(scope: &Fastify) {
    todo!()
}

/// True when the client declared a Content-Length above the cap.
pub fn declared_length_exceeds_cap(headers: &HttpHeaders) -> bool {
    todo!()
}

/// Reply to an upload BEFORE its body was consumed. `Connection: close` makes the server shut the socket once the reply is flushed,
/// instead of reading the rest of the (possibly huge) body just to discard it, which also stops the client's upload. For every refusal
/// that precedes or interrupts the body read; a reply sent after the body was fully received needs no such care.
pub fn refuse_upload(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    todo!()
}

/// A fresh temp path inside `dir` for an in-flight upload (renamed into place on success).
pub fn upload_temp_path(dir: &str) -> String {
    todo!()
}

/// Best-effort removal of a temp/partial upload; a missing file is not an error.
pub async fn discard_upload(path: &str) {
    todo!()
}

/// Stream the raw request body into `path` (created exclusively, `mode` if given), counting bytes and aborting the moment
/// `MAX_UPLOAD_BYTES` is exceeded. Resolves with the byte count. On ANY failure (cap, client abort, ENOSPC, …) the partial file is
/// unlinked before the error propagates.
///
/// Never destroys `source`: the route owns the request. Bailing on the cap leaves it unread, and the route ends it with
/// [`refuse_upload`].
pub async fn receive_upload(source: &IncomingMessage, path: &str, mode: Option<u32>) -> Result<i64> {
    todo!()
}

/// boxes: the raw request body as a stream for a writer that is not a local file (a box project's upload goes straight into the box link,
/// never buffered whole). Counts what arrives into `counter` and fails with [`UploadTooLargeError`] the moment `MAX_UPLOAD_BYTES` is
/// exceeded. Like [`receive_upload`], it never destroys `source`.
pub fn capped_upload_body(source: &IncomingMessage, counter: Rc<Cell<i64>>) -> Readable {
    todo!()
}
