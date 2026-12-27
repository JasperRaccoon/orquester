//! Port of apps/daemon/src/desktops/automation/screenshot.test.ts
use super::*;
use orq_desktops_x11_1::desktops::automation::pixels::{DesktopPixelFormat, ImageByteOrder};

const FORMAT: DesktopPixelFormat = DesktopPixelFormat { byte_order: ImageByteOrder::Lsb, red_mask: 0xff0000, green_mask: 0xff00, blue_mask: 0xff };

/// 64×32 BGRX pixels, as the engine captures them: left half red, right half blue.
fn capture() -> PixelImage {
    let row = [0x00ff_0000_u32; 32].into_iter().chain([0x0000_00ff; 32]).flat_map(u32::to_le_bytes);
    let row: Vec<u8> = row.collect();
    PixelImage { width: 64, height: 32, pixels: row.repeat(32).into(), format: FORMAT }
}

/// a capture's raw pixels are handed to the image workers (not copied) and fitted there: PNG at the long-edge bound, with the scale
/// back to display pixels
///
/// TS checks that the buffer was transferred (`byteLength` 0 afterwards); here the capture is taken by value.
#[rt::test]
async fn a_captures_raw_pixels_are_fitted_in_the_image_workers() {
    let shot = encode_desktop_screenshot(capture(), Some(32)).await.unwrap();
    assert_eq!(shot.mime_type, DesktopScreenshotMimeType::Png);
    assert_eq!((shot.width, shot.height, shot.scale), (32, 16, 2.0));
    assert_eq!(&shot.data[1..4], b"PNG");

    let full = encode_desktop_screenshot(capture(), None).await.unwrap();
    assert_eq!((full.width, full.height, full.scale), (64, 32, 1.0), "never scaled up");
    assert_eq!(encode_desktop_screenshot(capture(), Some(0)).await.unwrap_err().name(), "RangeError");
    device_images().close().await;
}
