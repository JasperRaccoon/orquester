//! Port of apps/daemon/src/devices/thumbnails.ts: lease thumbnails for the fleet view (phase 2 spec §2.9, §2.11: ≈1 fps JPEGs, ~20
//! kbit/s per card, never video): the daemon asks the host's hub for a screenshot (serve-emu or serve-sim `POST
//! …/api/screenshot?device=`, with the hub token), shrinks it to the asked width and re-encodes it as JPEG with the in-tree encoder
//! (`screenshot_image.rs`) in the image workers (`image_pool.rs`: off the event loop; a lease's queued frame gives way to its newer
//! one). One capture per lease per [`THUMBNAIL_CACHE_MS`]: concurrent viewers share it.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DeviceStreamKind;
use rt::fetch::FetchFn;
use rt::{ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// A thumbnail is reused for this long.
const THUMBNAIL_CACHE_MS: i64 = 1_000;
const HUB_TIMEOUT_MS: i64 = 10_000;

/// Where a lease's screen is captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbnailSource {
    /// The hub's loopback origin.
    pub origin: String,
    pub token: Option<String>,
    /// `serve-emu` (Android) or `serve-sim` (iOS); never `vphone`.
    pub stream_kind: DeviceStreamKind,
    pub device_param: String,
}

/// The hub answered no usable screenshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbnailError {
    pub message: String,
}
impl ThumbnailError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for ThumbnailError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// The constructor argument of [`DeviceThumbnails`].
#[derive(Clone)]
pub struct DeviceThumbnailsDeps {
    /// Epoch ms.
    pub now: Rc<dyn Fn() -> i64>,
    /// `fetch` when `None`.
    pub fetch: Option<FetchFn>,
}

/// One capture. Identity (`Promise::ptr_eq` of `done`) is what TS's `===` compares.
struct Entry {
    at: i64,
    width: i64,
    done: Promise<rt::Result<Bytes>>,
}

/// The captures now. Shared as `Rc<DeviceThumbnails>`.
pub struct DeviceThumbnails {
    deps: DeviceThumbnailsDeps,
    entries: RefCell<IndexMap<String, Entry>>,
}
impl DeviceThumbnails {
    pub fn new(deps: DeviceThumbnailsDeps) -> Rc<Self> {
        Rc::new(Self { deps, entries: RefCell::default() })
    }

    /// The lease's thumbnail: the cached one (same width, younger than the cache time), else a new capture, started now. Fails with
    /// a [`ThumbnailError`].
    pub fn get(self: &Rc<Self>, lease_id: &str, source: ThumbnailSource, width: i64) -> Promise<rt::Result<Bytes>> {
        todo!()
    }

    pub fn forget(&self, lease_id: &str) {
        self.entries.borrow_mut().shift_remove(lease_id);
    }
}
