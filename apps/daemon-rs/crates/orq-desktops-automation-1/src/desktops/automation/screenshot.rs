//! Port of apps/daemon/src/desktops/automation/screenshot.ts
//!
//! A desktop capture as the image an agent gets: the raw pixels from `DesktopAutomation::capture` are converted to RGB
//! (`pixels.rs`), scaled down (area average) so its long edge is at most `max_size`, then sent as PNG when its base64 fits the MCP
//! image cap (`DEVICE_SCREENSHOT_MAX_BASE64_CHARS`), else as a JPEG halved until it does. The work runs in the daemon's image workers
//! (`devices/image_pool.rs`), never on the event loop.
//!
//! A point (px, py) of the image is display (capture.origin.x + px * scale, capture.origin.y + py * scale).
use bytes::Bytes;
use orq_api_5::api_pkg::DesktopScreenshotMimeType;
use orq_devices_2::devices::image_pool::PixelImage;

/// A capture encoded as the image an action returns (PNG when it fits, else a JPEG; long edge ≤ `max_size`).
#[derive(Clone, Debug, PartialEq)]
pub struct EncodedDesktopScreenshot {
    pub mime_type: DesktopScreenshotMimeType,
    pub data: Bytes,
    /// The image's size.
    pub width: i64,
    pub height: i64,
    /// Display pixels per image pixel (≥ 1): the capture's width over the image's.
    pub scale: f64,
}

/// Encode a capture (`DesktopCapture` or a [`PixelImage`]; its pixels move to the worker). `max_size` defaults to
/// `DESKTOP_SCREENSHOT_DEFAULT_MAX`. Rejects with `ImagePoolBusyError` when the workers' queue is full, and with a `RangeError` for a
/// `max_size` below 1 (the routes validate 320–3840 first).
pub async fn encode_desktop_screenshot(capture: impl Into<PixelImage>, max_size: Option<i64>) -> rt::Result<EncodedDesktopScreenshot> {
    todo!()
}
