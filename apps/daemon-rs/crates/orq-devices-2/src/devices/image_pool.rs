//! Port of apps/daemon/src/devices/image-pool.ts: images off the event loop. The device fleet view's thumbnails and the agents'
//! device and desktop screenshots are decoded, scaled and (re-)encoded (`screenshot_image.rs`, ~300 ms for a 720×1280 frame) in a
//! small pool of worker threads (`image_worker.rs`).
//!
//! - **Bounded.** At most 2 workers, started on demand and stopped after 60 s idle; at most 32 jobs wait, beyond that a job is
//!   refused ([`ImagePoolBusyError`]).
//! - **Coalescing.** A keyed job (a thumbnail: the lease id) replaces a queued job of the same key that has not started: the stale
//!   frame is never encoded, and its callers get the newer result.
//! - **Agent first.** Screenshots (unkeyed: each one is an agent's answer) queue ahead of thumbnails.
//! - **Deadline.** A job running longer than 30 s ends its worker (the next job starts a fresh one) and fails; so does a worker
//!   that crashes.
//!
//! A job is queued when its future is first polled: a caller that does not await it at once wraps it in `rt::spawn`.
use super::screenshot_image::FittedScreenshot;
use bytes::Bytes;
use orq_desktops_x11_1::desktops::automation::pixels::DesktopPixelFormat;
use orq_root_5::ts_worker::Worker;
use rt::ErrorClass;
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// A desktop capture's raw 32-bit pixels, as [`ImageWorkerPool::fit_pixels`] takes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelImage {
    pub width: i64,
    pub height: i64,
    pub pixels: Bytes,
    pub format: DesktopPixelFormat,
}

/// What a worker is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageJob {
    Thumbnail { image: Bytes, width: i64 },
    Fit { png: Bytes, max_base64_chars: i64 },
    FitPixels { image: PixelImage, max_long_edge: i64, max_base64_chars: i64 },
}

/// What it answers: `Fit` for both `Fit` and `FitPixels` jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageResult {
    Thumbnail { data: Bytes },
    Fit(FittedScreenshot),
}

/// Main thread → worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageWorkerRequest {
    pub id: i64,
    pub job: ImageJob,
}

/// Worker → main thread: the result, or the error's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageWorkerReply {
    pub id: i64,
    pub result: Result<ImageResult, String>,
}

/// The queue is full: try again shortly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImagePoolBusyError;
impl ErrorClass for ImagePoolBusyError {
    fn name(&self) -> Cow<'static, str> {
        "ImagePoolBusyError".into()
    }
    fn message(&self) -> String {
        "The device image workers are busy.".into()
    }
}

/// One of the pool's threads.
pub type ImageWorker = Worker<ImageWorkerRequest, ImageWorkerReply>;

/// A replacement of the workers' `postMessage`: gets the worker and the request, and sends it with `worker.post_message` when (and
/// if) it wants.
pub type PostMessageFn = Rc<dyn Fn(ImageWorker, ImageWorkerRequest)>;

/// The pool. [`device_images`] is the daemon's one.
pub struct ImageWorkerPool {
    /// Every request goes out through it when set ([`Self::mock_post_message`]).
    post_message: RefCell<Option<PostMessageFn>>,
}
impl ImageWorkerPool {
    /// A pool without workers yet: they start on demand.
    pub fn new() -> Rc<Self> {
        Rc::new(Self { post_message: RefCell::default() })
    }

    /// `t.mock.method(Worker.prototype, "postMessage", f)`, for tests: this pool's requests go to `f` instead of their worker.
    /// `None` restores the real one.
    pub fn mock_post_message(&self, f: Option<PostMessageFn>) {
        *self.post_message.borrow_mut() = f;
    }

    /// A PNG (a JPEG passes through) as a JPEG at most `width` px wide; `key` (the lease) coalesces queued frames.
    pub async fn thumbnail(self: &Rc<Self>, key: &str, image: Bytes, width: i64) -> rt::Result<Bytes> {
        todo!()
    }

    /// `fit_screenshot` in a worker: the PNG when it fits, else a JPEG scaled until it does.
    pub async fn fit(self: &Rc<Self>, png: Bytes, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
        todo!()
    }

    /// A desktop capture's raw 32-bit pixels converted to RGB (`pixels_to_rgb`) and `fit_rgb_screenshot` in a worker: scaled to
    /// `max_long_edge`, as PNG when it fits, else a JPEG scaled until it does. The pixels are handed over, not copied.
    pub async fn fit_pixels(self: &Rc<Self>, image: PixelImage, max_long_edge: i64, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
        todo!()
    }

    /// End every worker; queued and running jobs fail. A later job starts the pool again.
    pub async fn close(self: &Rc<Self>) {
        todo!()
    }
}

thread_local!(static DEVICE_IMAGES: Rc<ImageWorkerPool> = ImageWorkerPool::new());

/// `deviceImages`: the daemon's one image pool (thumbnails and agent screenshots share its workers). The same object for the whole
/// thread.
pub fn device_images() -> Rc<ImageWorkerPool> {
    DEVICE_IMAGES.with(Rc::clone)
}
