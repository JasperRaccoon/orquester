//! Port of apps/daemon/src/devices/screenshot-image.test.ts. The `image` crate stands in for jpeg-js.
use super::*;
use rt::testing::fixture_bytes;

fn fixture(filter: usize) -> Bytes {
    fixture_bytes(&format!("src/devices/fixtures/image-codec/filter-{filter}.png")).into()
}

/// Width, height and RGB pixels.
fn decode_jpeg(jpeg: &[u8]) -> (i64, i64, Vec<u8>) {
    let image = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).expect("a decodable JPEG").into_rgb8();
    (image.width().into(), image.height().into(), image.into_raw())
}

fn base64_chars(bytes: &[u8]) -> i64 {
    rt::base64::encode(bytes).len() as i64
}

/// PNG filters preserve known colors through public thumbnail JPEG output
#[test]
fn png_filters_preserve_known_colors() {
    // Authored source colors, independently encoded by libpng; see the fixture README.
    let colors = [[220, 30, 20], [20, 200, 40], [30, 40, 210], [160, 160, 160]];
    for filter in 0..5 {
        let (width, height, data) = decode_jpeg(&thumbnail_jpeg(&fixture(filter), 32).unwrap());
        assert!(width > 0 && width <= 32);
        assert_eq!(width, height * 2);
        for (bar, expected) in colors.iter().enumerate() {
            let x = ((bar as f64 + 0.5) * width as f64 / 4.0).floor() as i64;
            let offset = ((height / 2 * width + x) * 3) as usize;
            for (channel, value) in expected.iter().enumerate() {
                let got = i32::from(data[offset + channel]);
                assert!((got - value).abs() <= 8, "filter {filter}, bar {bar}, channel {channel}: expected {value}, got {got}");
            }
        }
    }
}

/// fitting preserves an exact-cap PNG and returns a decodable JPEG within a smaller cap
#[test]
fn fitting_keeps_an_exact_cap_png_else_a_jpeg_within_the_cap() {
    let png = fixture(0);
    let small = fit_screenshot(&png, base64_chars(&png)).unwrap();
    assert_eq!(small.mime_type, DeviceImageMimeType::Png);
    assert_eq!((small.data.as_ptr(), small.data.len()), (png.as_ptr(), png.len()), "the same bytes, not a copy");
    let capped = fit_screenshot(&png, 900).unwrap();
    assert_eq!(capped.mime_type, DeviceImageMimeType::Jpeg);
    assert!(base64_chars(&capped.data) <= 900);
    let (width, height, _) = decode_jpeg(&capped.data);
    assert_eq!((width, height), (capped.width, capped.height));
    assert!(width < 64 && width == height * 2);
}

/// An exact reader for the 8-bit RGB PNGs `fit_rgb_screenshot` writes (the test's oracle).
fn read_rgb_png(png: &[u8]) -> (i64, i64, Vec<u8>) {
    let u32_at = |offset: usize| u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap()) as usize;
    assert_eq!(&png[12..16], b"IHDR");
    let (width, height) = (u32_at(16), u32_at(20));
    assert_eq!([png[24], png[25], png[28]], [8, 2, 0], "8-bit truecolour, not interlaced");
    let mut idat = Vec::new();
    let mut offset = 8;
    while offset < png.len() {
        if &png[offset + 4..offset + 8] == b"IDAT" {
            idat.extend_from_slice(&png[offset + 8..offset + 8 + u32_at(offset)]);
        }
        offset += 12 + u32_at(offset);
    }
    let raw = zlib::inflate_sync(&idat, ZlibOptions::default()).unwrap();
    let stride = width * 3;
    let mut data: Vec<u8> = Vec::new();
    for y in 0..height {
        let filter = usize::from(raw[y * (stride + 1)]);
        for x in 0..stride {
            let a = if x >= 3 { i32::from(data[y * stride + x - 3]) } else { 0 };
            let b = if y > 0 { i32::from(data[(y - 1) * stride + x]) } else { 0 };
            let c = if x >= 3 && y > 0 { i32::from(data[(y - 1) * stride + x - 3]) } else { 0 };
            let p = a + b - c;
            let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
            let paeth = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
            let predictor = [0, a, b, (a + b) >> 1, paeth][filter];
            data.push(((i32::from(raw[y * (stride + 1) + 1 + x]) + predictor) & 0xff) as u8);
        }
    }
    (width as i64, height as i64, data)
}

/// `count` bytes of the TS tests' generator: what `value` makes of the index and the seed.
fn noise(count: usize, mut seed: f64, value: impl Fn(usize, u32) -> u32) -> Bytes {
    (0..count)
        .map(|i| {
            // A double product, as in TS: it loses its low bits past 2^53.
            seed = f64::from(rt::num::to_int32(seed * 1_103_515_245.0 + 12_345.0) & 0x7fff_ffff);
            value(i, seed as u32) as u8
        })
        .collect::<Vec<u8>>()
        .into()
}

/// RGB fitting: an image within the bound is a lossless PNG of the same pixels
#[test]
fn an_image_within_the_bound_is_a_lossless_png() {
    // A gradient plus noise, so rows pick different filters.
    let data = noise(37 * 23 * 3, 3.0, |i, seed| if i % 7 == 0 { seed >> 23 } else { (i as u32 * 3) & 0xff });
    let fitted = fit_rgb_screenshot(&RgbImage { width: 37, height: 23, data: data.clone() }, 1920, 1 << 20).unwrap();
    assert_eq!(fitted.mime_type, DeviceImageMimeType::Png);
    assert_eq!((fitted.width, fitted.height), (37, 23));
    assert_eq!(read_rgb_png(&fitted.data), (37, 23, data.to_vec()));
}

/// RGB fitting: scaling to the long edge averages the source area each pixel covers
#[test]
fn scaling_averages_the_source_area() {
    // 3×1 gray 0, 90, 180 → 2×1: each output pixel covers 1.5 source pixels.
    let row = Bytes::from_static(&[0, 0, 0, 90, 90, 90, 180, 180, 180]);
    let scaled = fit_rgb_screenshot(&RgbImage { width: 3, height: 1, data: row }, 2, 1 << 20).unwrap();
    assert_eq!(read_rgb_png(&scaled.data), (2, 1, vec![30, 30, 30, 150, 150, 150]));
    // The long edge may be the height; the aspect ratio is kept.
    let tall = fit_rgb_screenshot(&RgbImage { width: 40, height: 100, data: vec![200; 40 * 100 * 3].into() }, 50, 1 << 20).unwrap();
    assert_eq!((tall.width, tall.height), (20, 50));
    assert!(read_rgb_png(&tall.data).2.iter().all(|value| *value == 200));
    let refused = fit_rgb_screenshot(&RgbImage { width: 2, height: 2, data: vec![0; 11].into() }, 10, 1 << 20).unwrap_err();
    assert!(refused.message().contains("not 2×2×3"), "{refused}");
}

/// RGB fitting: an image whose PNG is over the cap becomes a decodable JPEG within it
#[test]
fn an_image_over_the_cap_becomes_a_jpeg_within_it() {
    let data = noise(200 * 100 * 3, 11.0, |_, seed| seed >> 23);
    let fitted = fit_rgb_screenshot(&RgbImage { width: 200, height: 100, data }, 100, 6_000).unwrap();
    assert_eq!(fitted.mime_type, DeviceImageMimeType::Jpeg);
    assert!(base64_chars(&fitted.data) <= 6_000);
    let (width, height, _) = decode_jpeg(&fitted.data);
    assert_eq!((width, height), (fitted.width, fitted.height));
    assert!(fitted.width <= 100 && fitted.width == fitted.height * 2);
}
