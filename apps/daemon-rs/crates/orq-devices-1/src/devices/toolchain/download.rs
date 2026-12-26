//! Port of apps/daemon/src/devices/toolchain/download.ts: pinned downloads. Stream a URL to `<dest>.part`, check its SHA-256
//! against the pinned value, then rename it into place. A file already at `dest` with the right hash is reused (the archive is
//! downloaded once). [`DownloadFn`] is the seam tests replace.
use rt::LocalBoxFuture;
use rt::abort::AbortSignal;
use std::borrow::Cow;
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
    todo!()
}

/// The real [`DownloadFn`], with `fetch`.
pub async fn download_pinned(file: &PinnedDownload, dest: &str, options: DownloadOptions) -> rt::Result<()> {
    todo!()
}

/// [`download_pinned`] as a [`DownloadFn`].
pub fn download_pinned_fn() -> DownloadFn {
    Rc::new(|file, dest, options| Box::pin(async move { download_pinned(&file, &dest, options).await }))
}
