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
use rt::fs::{self, WriteStreamOptions};
use rt::stream::{Event, FromOptions, Readable, finished, generator};
use rt::{Error, ErrorClass, Result};
use std::borrow::Cow;
use serde_json::json;
use std::cell::{Cell, RefCell};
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
    scope.add_content_type_parser("application/octet-stream", |_request, payload| async move { Ok(payload) });
}

/// True when the client declared a Content-Length above the cap.
pub fn declared_length_exceeds_cap(headers: &HttpHeaders) -> bool {
    let declared = headers.get("content-length").map_or(f64::NAN, rt::num::number);
    declared.is_finite() && declared > MAX_UPLOAD_BYTES as f64
}

/// Reply to an upload BEFORE its body was consumed. `Connection: close` makes the server shut the socket once the reply is flushed,
/// instead of reading the rest of the (possibly huge) body just to discard it, which also stops the client's upload. For every refusal
/// that precedes or interrupts the body read; a reply sent after the body was fully received needs no such care.
pub fn refuse_upload(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.header("connection", "close");
    reply.code(status).send(json!({ "code": code, "message": message }))
}

/// A fresh temp path inside `dir` for an in-flight upload (renamed into place on success).
pub fn upload_temp_path(dir: &str) -> String {
    let id = rt::crypto::random_uuid();
    rt::path::join(&[dir, &format!(".orq-upload-{}.part", &id[..8])])
}

/// Best-effort removal of a temp/partial upload; a missing file is not an error.
pub async fn discard_upload(path: &str) {
    let _ = fs::unlink(path).await;
}

/// How often "rename" (keep both) looks for a free name when uploads race for each one it finds.
pub const MAX_UPLOAD_RENAME_ATTEMPTS: usize = 100;

/// The next `name (n).ext` beside `desired` (n = 1, 2, …) that `is_free` accepts. Backs the upload routes' "rename" (keep-both) conflict
/// resolution. A leading-dot name (".env") is kept whole: its dot is not an extension.
pub async fn next_available_name(desired: &str, is_free: impl AsyncFn(&str) -> Result<bool>) -> Result<String> {
    let (dir, base) = (rt::path::dirname(desired), rt::path::basename(desired));
    let (stem, ext) = base.split_at(base.rfind('.').filter(|dot| *dot > 0).unwrap_or(base.len()));
    let mut n = 1_i64;
    loop {
        let candidate = rt::path::join(&[&dir, &format!("{stem} ({n}){ext}")]);
        if is_free(&candidate).await? {
            return Ok(candidate);
        }
        n += 1;
    }
}

/// Stream the raw request body into `path` (created exclusively, `mode` if given), counting bytes and aborting the moment
/// `MAX_UPLOAD_BYTES` is exceeded. Resolves with the byte count. On ANY failure (cap, client abort, ENOSPC, …) the partial file is
/// unlinked before the error propagates.
///
/// Never destroys `source`: the route owns the request. Bailing on the cap leaves it unread, and the route ends it with
/// [`refuse_upload`].
pub async fn receive_upload(source: &IncomingMessage, path: &str, mode: Option<u32>) -> Result<i64> {
    let file = fs::create_write_stream(path, WriteStreamOptions { flags: Some("wx"), mode: mode.map(i64::from), ..Default::default() });
    // A write error (ENOSPC, EIO) can fire between two awaits; without a listener it would be an unhandled 'error' event. Capture it and
    // surface it below.
    let write_error: Rc<RefCell<Option<Error>>> = Rc::default();
    let first = write_error.clone();
    file.on_error(move |error| {
        first.borrow_mut().get_or_insert_with(|| error.clone());
    });
    let failed = || write_error.borrow().clone().map_or(Ok(()), Err);
    let received = async {
        let mut size = 0;
        // Surface EEXIST/EACCES/ENOTDIR on the temp file before reading the body.
        file.once(Event::Open).await?;
        let mut chunks = source.iter_keep();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            failed()?;
            size += chunk.len() as i64;
            if size > MAX_UPLOAD_BYTES {
                return Err(UploadTooLargeError::new().into());
            }
            if !file.write(chunk) {
                file.once(Event::Drain).await?;
            }
        }
        file.end();
        finished(&file).await?;
        failed()?;
        Ok::<i64, Error>(size)
    };
    let received = received.await;
    if received.is_err() {
        file.destroy();
        discard_upload(path).await;
    }
    received
}

/// boxes: the raw request body as a stream for a writer that is not a local file (a box project's upload goes straight into the box link,
/// never buffered whole). Counts what arrives into `counter` and fails with [`UploadTooLargeError`] the moment `MAX_UPLOAD_BYTES` is
/// exceeded. Like [`receive_upload`], it never destroys `source`.
pub fn capped_upload_body(source: &IncomingMessage, counter: Rc<Cell<i64>>) -> Readable {
    let source = source.clone();
    let chunks = generator(|out| async move {
        let mut chunks = source.iter_keep();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            counter.set(counter.get() + chunk.len() as i64);
            if counter.get() > MAX_UPLOAD_BYTES {
                return Err(UploadTooLargeError::new().into());
            }
            out.put(chunk).await;
        }
        Ok(())
    });
    Readable::from_stream_with(chunks, FromOptions { bytes: true, ..Default::default() })
}
