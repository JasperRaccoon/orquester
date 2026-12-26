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

/// One colour's bits, and their values scaled to 0…255.
struct Channel {
    mask: u32,
    shift: u32,
    max: u32,
    /// Every scaled value, for the channels short enough to list (a mask is the server's to choose).
    scale: Vec<u8>,
}
impl Channel {
    fn new(mask: u32) -> Self {
        // A mask without bits: everything is 0.
        let shift = if mask == 0 { 0 } else { mask.trailing_zeros() };
        let max = mask >> shift;
        let scale = if max <= 0xffff { (0..=max).map(|v| scaled(v, max)).collect() } else { Vec::new() };
        Self { mask, shift, max, scale }
    }
    fn value(&self, pixel: u32) -> u8 {
        let v = (pixel & self.mask) >> self.shift;
        self.scale.get(v as usize).copied().unwrap_or_else(|| scaled(v, self.max))
    }
}
fn scaled(v: u32, max: u32) -> u8 {
    // 0 / 0 is NaN, which casts to 0.
    (f64::from(v) * 255.0 / f64::from(max)).round() as u8
}

/// `count` 32-bit pixels in `format` → RGB, 3 bytes per pixel; a `RangeError` when `pixels` holds fewer.
pub fn pixels_to_rgb(pixels: &[u8], format: &DesktopPixelFormat, count: usize) -> rt::Result<Vec<u8>> {
    let wanted = count.checked_mul(4).filter(|wanted| *wanted <= pixels.len());
    let Some(pixels) = wanted.and_then(|wanted| pixels.get(..wanted)) else {
        return Err(rt::Error::range_error(format!("{} bytes hold fewer than {count} 32-bit pixels", pixels.len())));
    };
    let lsb = format.byte_order == ImageByteOrder::Lsb;
    let mut rgb = Vec::with_capacity(count * 3);
    if (format.red_mask, format.green_mask, format.blue_mask) == (0xff0000, 0xff00, 0xff) {
        // The usual layout: B G R X in memory (LSBFirst), X R G B (MSBFirst).
        let [r, g, b] = if lsb { [2, 1, 0] } else { [1, 2, 3] };
        for pixel in pixels.as_chunks::<4>().0 {
            rgb.extend([pixel[r], pixel[g], pixel[b]]);
        }
        return Ok(rgb);
    }
    let channels = [format.red_mask, format.green_mask, format.blue_mask].map(Channel::new);
    for pixel in pixels.as_chunks::<4>().0 {
        let pixel = if lsb { u32::from_le_bytes(*pixel) } else { u32::from_be_bytes(*pixel) };
        rgb.extend([channels[0].value(pixel), channels[1].value(pixel), channels[2].value(pixel)]);
    }
    Ok(rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rust only: the TS covers this through the engine's and the image pool's tests. Expected values are the TS function's.
    #[test]
    fn pixels_follow_the_masks_and_the_byte_order() {
        use ImageByteOrder::{Lsb, Msb};
        let pixels = [0x34, 0x12, 0x56, 0x78, 0xff, 0xe0, 0x07, 0x9a];
        let cases: [(ImageByteOrder, [u32; 3], [u8; 6]); 8] = [
            (Lsb, [0xff0000, 0xff00, 0xff], [86, 18, 52, 7, 224, 255]),
            (Lsb, [0xf800, 0x7e0, 0x1f], [16, 69, 165, 230, 28, 255]),
            (Lsb, [0x3ff00000, 0xffc00, 0x3ff], [225, 97, 141, 104, 126, 64]),
            (Lsb, [0, 0xffffffff, 0xff], [0, 120, 52, 0, 153, 255]),
            (Msb, [0xff0000, 0xff00, 0xff], [18, 86, 120, 224, 7, 154]),
            (Msb, [0xf800, 0x7e0, 0x1f], [82, 206, 197, 0, 243, 214]),
            (Msb, [0x3ff00000, 0xffc00, 0x3ff], [208, 37, 158, 255, 0, 230]),
            (Msb, [0, 0xffffffff, 0xff], [0, 52, 120, 0, 255, 154]),
        ];
        for (byte_order, [red_mask, green_mask, blue_mask], rgb) in cases {
            let format = DesktopPixelFormat { byte_order, red_mask, green_mask, blue_mask };
            assert_eq!(pixels_to_rgb(&pixels, &format, 2).unwrap(), rgb, "{format:x?}");
            assert_eq!(pixels_to_rgb(&pixels, &format, 3).unwrap_err().to_string(), "RangeError: 8 bytes hold fewer than 3 32-bit pixels");
        }
    }
}
