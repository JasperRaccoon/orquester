//! Port of apps/daemon/src/devices/thumbnails.ts: lease thumbnails for the fleet view (≈1 fps JPEGs, ~20
//! kbit/s per card, never video): the daemon asks the host's hub for a screenshot (serve-emu or serve-sim `POST
//! …/api/screenshot?device=`, with the hub token), shrinks it to the asked width and re-encodes it as JPEG with the in-tree encoder
//! (`screenshot_image.rs`) in the image workers (`image_pool.rs`: off the event loop; a lease's queued frame gives way to its newer
//! one). One capture per lease per [`THUMBNAIL_CACHE_MS`]: concurrent viewers share it.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DeviceStreamKind;
use orq_devices_2::devices::image_pool::{ImagePoolBusyError, device_images};
use rt::abort::AbortSignal;
use rt::fetch::{FetchFn, RequestInit, global_fetch};
use rt::uri::encode_uri_component;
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
    fn class_name(&self) -> Cow<'static, str> {
        "ThumbnailError".into()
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
        let now = (self.deps.now)();
        if let Some(cached) = self.entries.borrow().get(lease_id)
            && cached.width == width
            && now - cached.at < THUMBNAIL_CACHE_MS
        {
            return cached.done.clone();
        }
        let done = rt::spawn(capture(self.deps.fetch.clone(), lease_id.to_owned(), source, width));
        self.entries.borrow_mut().insert(lease_id.to_owned(), Entry { at: now, width, done: done.clone() });
        // A failed capture is not reused.
        let (this, lease_id, capturing) = (self.clone(), lease_id.to_owned(), done.clone());
        rt::spawn(async move {
            if capturing.clone().await.is_err() {
                let mut entries = this.entries.borrow_mut();
                if entries.get(&lease_id).is_some_and(|entry| entry.done.ptr_eq(&capturing)) {
                    entries.shift_remove(&lease_id);
                }
            }
        })
        .detach();
        done
    }

    pub fn forget(&self, lease_id: &str) {
        self.entries.borrow_mut().shift_remove(lease_id);
    }
}

async fn capture(fetch: Option<FetchFn>, lease_id: String, source: ThumbnailSource, width: i64) -> rt::Result<Bytes> {
    let origin = source.origin.strip_suffix('/').unwrap_or(&source.origin);
    let url = format!("{origin}/vendor/{}/api/screenshot?device={}", source.stream_kind, encode_uri_component(&source.device_param));
    let mut headers = vec![("content-type", "application/json".to_owned())];
    if let Some(token) = source.token.as_deref().filter(|token| !token.is_empty()) {
        headers.push(("authorization", format!("Bearer {token}")));
    }
    let init = RequestInit {
        method: Some("POST".to_owned()),
        headers: headers.into(),
        body: "{}".into(),
        signal: Some(AbortSignal::timeout(HUB_TIMEOUT_MS)),
        ..Default::default()
    };
    let unreachable = |error: rt::Error| ThumbnailError::new(format!("The device hub could not be reached ({}).", error.message()));
    let response = fetch.unwrap_or_else(global_fetch)(url, init).await.map_err(unreachable)?;
    if !response.ok() {
        return Err(ThumbnailError::new(format!("The device hub answered {} for the screenshot.", response.status())).into());
    }
    let bytes = Bytes::from(response.bytes().await.map_err(unreachable)?);
    device_images().thumbnail(&lease_id, bytes, width).await.map_err(|error| {
        ThumbnailError::new(if error.is::<ImagePoolBusyError>() {
            "Too many thumbnails are being made right now; the next one follows shortly."
        } else {
            "The device hub's screenshot is not an image this build can read."
        })
        .into()
    })
}

#[cfg(test)]
#[path = "thumbnails_test.rs"]
mod thumbnails_test;
