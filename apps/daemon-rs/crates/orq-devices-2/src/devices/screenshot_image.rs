//! Port of apps/daemon/src/devices/screenshot-image.ts: screenshots for an MCP image block. Devices (devices spec §9): the PNG
//! agent-device saves, kept as PNG when its base64 fits the cap, else re-encoded as JPEG and halved until it does. Desktops
//! (desktop agents spec R1.8): a raw RGB capture, scaled (area average) to a long-edge bound, then the same PNG-else-JPEG fit.
//! Holds a small PNG decoder (8-bit, non-interlaced) and encoder, and a baseline JPEG encoder (4:4:4, the standard tables).
//! Synchronous and CPU-bound: the daemon runs these in its image workers (`image_pool.rs`), never on the event loop.
use bytes::Bytes;
use orq_devices_1::devices::host::DeviceActionImage;

/// As `html-preview`'s `MAX_SCREENSHOT_BASE64_CHARS`: the largest image an MCP result inlines.
pub const DEVICE_SCREENSHOT_MAX_BASE64_CHARS: i64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbImage {
    pub width: i64,
    pub height: i64,
    /// RGB, 3 bytes per pixel, row-major.
    pub data: Bytes,
}

/// A PNG or JPEG and its size: the image an action's outcome carries.
pub type FittedScreenshot = DeviceActionImage;

/// The PNG as-is (the same bytes, not a copy) when its base64 fits `max_base64_chars`; else JPEG (quality 80), halved until it
/// fits (at worst 1/16 scale).
pub fn fit_screenshot(png: &Bytes, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
    todo!()
}

/// Raw RGB scaled down (area average, never up) so its long edge is at most `max_long_edge`, as PNG when its base64 fits
/// `max_base64_chars`, else as [`fit_screenshot`]'s halving JPEG.
pub fn fit_rgb_screenshot(image: &RgbImage, max_long_edge: i64, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
    todo!()
}

/// A PNG (or a JPEG passed through) as a JPEG at most `width` px wide (integer-factor box downscale; never upscaled).
pub fn thumbnail_jpeg(image: &Bytes, width: i64) -> rt::Result<Bytes> {
    todo!()
}
