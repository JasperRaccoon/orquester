//! Port of apps/daemon/src/devices/toolchain/download.ts: pinned downloads. Stream a URL to `<dest>.part`, check its SHA-256
//! against the pinned value, then rename it into place. A file already at `dest` with the right hash is reused (the archive is
//! downloaded once). [`DownloadFn`] is the seam tests replace.
use rt::abort::AbortSignal;
use rt::fetch::{Redirect, RequestInit};
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions, WriteStreamOptions};
use rt::stream::{PipelineOptions, Transform, TransformOptions, pipeline_with};
use rt::{Error, LocalBoxFuture, num};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A file and its pinned checksum. Its strings are `Cow`, so the pinned tables are constants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedDownload {
    pub url: Cow<'static, str>,
    pub sha256: Cow<'static, str>,
    /// Expected size in bytes, for progress when the server sends none.
    pub size: Option<i64>,
}

/// Bytes received, and the total when known.
pub type DownloadProgressFn = Rc<dyn Fn(i64, Option<i64>)>;

/// The last argument of [`DownloadFn`].
#[derive(Clone, Default)]
pub struct DownloadOptions {
    pub signal: AbortSignal,
    pub on_progress: Option<DownloadProgressFn>,
}

/// `(file, dest, options)`: fetch a pinned file to `dest`.
pub type DownloadFn = Rc<dyn Fn(PinnedDownload, String, DownloadOptions) -> LocalBoxFuture<'static, rt::Result<()>>>;

/// The file's SHA-256 (hex), or `None` when it cannot be read.
pub async fn sha256_file(path: &str) -> Option<String> {
    let mut hash = rt::crypto::sha256();
    let mut chunks = fs::create_read_stream(path, ReadStreamOptions::default()).iter();
    while let Some(chunk) = chunks.next().await {
        hash.push(chunk.ok()?);
    }
    Some(hash.digest_hex())
}

/// The real [`DownloadFn`], with `fetch`.
pub async fn download_pinned(file: &PinnedDownload, dest: &str, options: DownloadOptions) -> rt::Result<()> {
    if sha256_file(dest).await.is_some_and(|digest| digest == file.sha256) {
        return Ok(());
    }
    fs::mkdir(&rt::path::dirname(dest), MkdirOptions::RECURSIVE).await?;
    let part = format!("{dest}.part");
    let response = rt::fetch(&file.url, RequestInit { signal: Some(options.signal.clone()), redirect: Some(Redirect::Follow), ..Default::default() }).await?;
    let body = response.body().filter(|_| response.ok()).ok_or_else(|| Error::new(format!("Downloading {} failed: HTTP {}", file.url, response.status())))?;
    let length = response.header("content-length").map_or(0.0, num::number);
    let total = if length.is_nan() || length == 0.0 { file.size.filter(|size| *size != 0) } else { Some(length as i64) };
    let hash = Rc::new(RefCell::new(rt::crypto::sha256()));
    let received = Rc::new(Cell::new(0_i64));
    let last_report = Cell::new(0_i64);
    let meter = Transform::new(TransformOptions::new().transform({
        let (hash, received, on_progress) = (hash.clone(), received.clone(), options.on_progress.clone());
        move |_, chunk, callback| {
            hash.borrow_mut().push(&chunk);
            received.set(received.get() + chunk.len() as i64);
            let now = rt::time::now_ms();
            if let Some(on_progress) = &on_progress
                && now - last_report.get() > 500
            {
                last_report.set(now);
                on_progress(received.get(), total);
            }
            callback.push(chunk);
        }
    }));
    let stored = async {
        let out = fs::create_write_stream(&part, WriteStreamOptions { mode: Some(0o600), ..Default::default() });
        pipeline_with(&[&body.to_readable(), &meter, &out], PipelineOptions { signal: Some(options.signal.clone()), ..Default::default() }).await?;
        let digest = hash.replace(rt::crypto::sha256()).digest_hex();
        if digest != file.sha256 {
            return Err(Error::new(format!("The download of {} did not match its pinned checksum (got {digest}).", file.url)));
        }
        fs::rename(&part, dest).await?;
        if let Some(on_progress) = &options.on_progress {
            on_progress(received.get(), total);
        }
        Ok(())
    }
    .await;
    fs::rm(&part, RmOptions::FORCE).await?;
    stored
}

/// [`download_pinned`] as a [`DownloadFn`].
pub fn download_pinned_fn() -> DownloadFn {
    Rc::new(|file, dest, options| Box::pin(async move { download_pinned(&file, &dest, options).await }))
}
