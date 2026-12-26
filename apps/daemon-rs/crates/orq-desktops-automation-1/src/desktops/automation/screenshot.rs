//! Port of apps/daemon/src/desktops/automation/screenshot.ts
//!
//! A desktop capture as the image an agent gets: the raw pixels from `DesktopAutomation::capture` are converted to RGB
//! (`pixels.rs`), scaled down (area average) so its long edge is at most `max_size`, then sent as PNG when its base64 fits the MCP
//! image cap (`DEVICE_SCREENSHOT_MAX_BASE64_CHARS`), else as a JPEG halved until it does. The work runs in the daemon's image workers
//! (`devices/image_pool.rs`), never on the event loop.
//!
//! A point (px, py) of the image is display (capture.origin.x + px * scale, capture.origin.y + py * scale).
use bytes::Bytes;
use orq_api_5::api_pkg::{DESKTOP_SCREENSHOT_DEFAULT_MAX, DesktopScreenshotMimeType};
use orq_devices_2::devices::image_pool::{PixelImage, device_images};
use orq_devices_2::devices::screenshot_image::DEVICE_SCREENSHOT_MAX_BASE64_CHARS;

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
    let max_size = max_size.unwrap_or(DESKTOP_SCREENSHOT_DEFAULT_MAX);
    if max_size < 1 {
        return Err(rt::Error::range_error(format!("maxSize must be a positive integer, not {max_size}")));
    }
    let capture = capture.into();
    let capture_width = capture.width;
    let fitted = device_images().fit_pixels(capture, max_size, DEVICE_SCREENSHOT_MAX_BASE64_CHARS).await?;
    let mime_type = DesktopScreenshotMimeType::from_name(fitted.mime_type.as_str()).unwrap_or(DesktopScreenshotMimeType::Png);
    Ok(EncodedDesktopScreenshot { mime_type, data: fitted.data, width: fitted.width, height: fitted.height, scale: capture_width as f64 / fitted.width as f64 })
}

#[cfg(test)]
#[path = "screenshot_test.rs"]
mod screenshot_test;
