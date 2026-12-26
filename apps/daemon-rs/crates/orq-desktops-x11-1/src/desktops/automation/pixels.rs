//! Port of apps/daemon/src/desktops/automation/pixels.ts
//!
//! A desktop capture's raw pixels and their conversion to RGB. The engine copies GetImage's 32-bit pixels as the server sent
//! them; the conversion runs in the image workers, never on the event loop, so everything here is `Send`.

pub use crate::desktops::x11::protocol::ImageByteOrder;

/// How a capture's pixels are laid out: 32 bits each, in the server's image byte order, its channels under the root visual's
/// masks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopPixelFormat {
    pub byte_order: ImageByteOrder,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

/// `count` 32-bit pixels in `format` → RGB, 3 bytes per pixel; a `RangeError` when `pixels` holds fewer.
pub fn pixels_to_rgb(pixels: &[u8], format: &DesktopPixelFormat, count: usize) -> rt::Result<Vec<u8>> {
    let _ = (pixels, format, count);
    todo!()
}
