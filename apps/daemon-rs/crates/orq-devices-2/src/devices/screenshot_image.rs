//! Port of apps/daemon/src/devices/screenshot-image.ts: screenshots for an MCP image block. Devices (devices spec §9): the PNG
//! agent-device saves, kept as PNG when its base64 fits the cap, else re-encoded as JPEG and halved until it does. Desktops
//! (desktop agents spec R1.8): a raw RGB capture, scaled (area average) to a long-edge bound, then the same PNG-else-JPEG fit.
//! Holds a small PNG decoder (8-bit, non-interlaced) and encoder, and a baseline JPEG encoder (4:4:4, the standard tables).
//! Synchronous and CPU-bound: the daemon runs these in its image workers (`image_pool.rs`), never on the event loop.
use bytes::Bytes;
use orq_devices_1::devices::host::{DeviceActionImage, DeviceImageMimeType};
use rt::Error;
use rt::num::round;
use rt::zlib::{self, ZlibOptions};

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

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// `buffer.readUInt32BE(offset)`, with Node's errors.
fn read_u32_be(bytes: &[u8], offset: usize) -> rt::Result<u32> {
    if let Some(&[a, b, c, d]) = bytes.get(offset..offset + 4) {
        return Ok(u32::from_be_bytes([a, b, c, d]));
    }
    Err(match bytes.len().checked_sub(4) {
        None => Error::node("RangeError", "ERR_BUFFER_OUT_OF_BOUNDS", "Attempt to access memory outside buffer bounds"),
        Some(last) => Error::node("RangeError", "ERR_OUT_OF_RANGE", format!("The value of \"offset\" is out of range. It must be >= 0 and <= {last}. Received {offset}")),
    })
}

/// A PNG's width and height from its header, or `None` when it is not a PNG.
fn png_size(png: &[u8]) -> Option<(i64, i64)> {
    if png.len() < 24 || !png.starts_with(&PNG_SIGNATURE) || &png[12..16] != b"IHDR" {
        return None;
    }
    Some((read_u32_be(png, 16).ok()?.into(), read_u32_be(png, 20).ok()?.into()))
}

/// Decode an 8-bit, non-interlaced PNG (gray, RGB, palette, with or without alpha; alpha is dropped).
fn decode_png(png: &[u8]) -> rt::Result<RgbImage> {
    if !png.starts_with(&PNG_SIGNATURE) {
        return Err(Error::new("not a PNG"));
    }
    let mut offset = 8;
    let (mut width, mut height) = (0_usize, 0_usize);
    let mut color_type = None;
    let mut palette = None;
    let mut idat = Vec::new();
    while offset + 8 <= png.len() {
        let length = read_u32_be(png, offset)? as usize;
        let kind = &png[offset + 4..offset + 8];
        let start = offset + 8;
        let body = &png[start..(start + length).min(png.len())];
        offset += 12 + length;
        match kind {
            b"IHDR" => {
                width = read_u32_be(body, 0)? as usize;
                height = read_u32_be(body, 4)? as usize;
                color_type = body.get(9).copied();
                match body.get(8) {
                    Some(8) => {}
                    Some(depth) => return Err(Error::new(format!("unsupported PNG bit depth {depth}"))),
                    None => return Err(Error::new("unsupported PNG bit depth undefined")),
                }
                if body.get(12) != Some(&0) {
                    return Err(Error::new("interlaced PNGs are not supported"));
                }
            }
            b"PLTE" => palette = Some(body),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
    }
    let channels = match color_type {
        Some(0 | 3) => 1,
        Some(2) => 3,
        Some(4) => 2,
        Some(6) => 4,
        _ => 0,
    };
    if channels == 0 || width == 0 || height == 0 {
        return Err(Error::new("unsupported PNG"));
    }
    let palette = if color_type == Some(3) { Some(palette.ok_or_else(|| Error::new("PNG palette missing"))?) } else { None };
    let raw = zlib::inflate_sync(&idat, ZlibOptions::default())?;
    let stride = width * channels;
    // The product passes 64 bits for the largest sizes a header can name.
    if (raw.len() as u128) < height as u128 * (stride as u128 + 1) {
        return Err(Error::new("truncated PNG"));
    }
    let mut pixels = vec![0_u8; height * stride];
    for y in 0..height {
        let filter = raw[y * (stride + 1)];
        let src = y * (stride + 1) + 1;
        let dst = y * stride;
        for x in 0..stride {
            let value = i32::from(raw[src + x]);
            let a = if x >= channels { i32::from(pixels[dst + x - channels]) } else { 0 };
            let b = if y > 0 { i32::from(pixels[dst - stride + x]) } else { 0 };
            let c = if x >= channels && y > 0 { i32::from(pixels[dst - stride + x - channels]) } else { 0 };
            let out = match filter {
                0 => value,
                1 => value + a,
                2 => value + b,
                3 => value + ((a + b) >> 1),
                4 => value + paeth_predictor(a, b, c),
                _ => return Err(Error::new(format!("bad PNG filter {filter}"))),
            };
            pixels[dst + x] = (out & 0xff) as u8;
        }
    }
    let mut rgb = Vec::with_capacity(width * height * 3);
    for pixel in pixels.chunks_exact(channels) {
        match palette {
            Some(palette) => {
                let index = usize::from(pixel[0]) * 3;
                rgb.extend((0..3).map(|channel| palette.get(index + channel).copied().unwrap_or(0)));
            }
            None if channels <= 2 => rgb.extend([pixel[0]; 3]),
            None => rgb.extend_from_slice(&pixel[..3]),
        }
    }
    Ok(RgbImage { width: width as i64, height: height as i64, data: rgb.into() })
}

/// The Paeth predictor: whichever of left, above and upper left is nearest to `a + b - c`.
fn paeth_predictor(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Shrink by an integer factor (each output pixel averages a `factor`×`factor` block).
fn downscale(image: &RgbImage, factor: i64) -> RgbImage {
    if factor <= 1 {
        return image.clone();
    }
    let width = (image.width / factor).max(1);
    let height = (image.height / factor).max(1);
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let mut sums = [0_i64; 3];
            let mut n = 0_i64;
            for row in y * factor..((y + 1) * factor).min(image.height) {
                for column in x * factor..((x + 1) * factor).min(image.width) {
                    let i = ((row * image.width + column) * 3) as usize;
                    for (sum, value) in sums.iter_mut().zip(&image.data[i..i + 3]) {
                        *sum += i64::from(*value);
                    }
                    n += 1;
                }
            }
            data.extend(sums.map(|sum| round(sum as f64 / n as f64) as u8));
        }
    }
    RgbImage { width, height, data: data.into() }
}

/// Base64 length of `bytes` bytes.
fn base64_length(bytes: usize) -> i64 {
    bytes.div_ceil(3) as i64 * 4
}

/// JPEG (quality 80), halved until its base64 fits (at worst 1/16 scale).
fn jpeg_to_fit(image: &RgbImage, max_base64_chars: i64) -> FittedScreenshot {
    let mut factor = 1;
    loop {
        let scaled = downscale(image, factor);
        let jpeg = encode_jpeg(&scaled, 80.0);
        if base64_length(jpeg.len()) <= max_base64_chars || factor >= 16 {
            return FittedScreenshot { mime_type: DeviceImageMimeType::Jpeg, data: jpeg, width: scaled.width, height: scaled.height };
        }
        factor *= 2;
    }
}

/// The PNG as-is (the same bytes, not a copy) when its base64 fits `max_base64_chars`; else JPEG (quality 80), halved until it
/// fits (at worst 1/16 scale).
pub fn fit_screenshot(png: &Bytes, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
    let (width, height) = png_size(png).ok_or_else(|| Error::new("not a PNG"))?;
    if base64_length(png.len()) <= max_base64_chars {
        return Ok(FittedScreenshot { mime_type: DeviceImageMimeType::Png, data: png.clone(), width, height });
    }
    Ok(jpeg_to_fit(&decode_png(png)?, max_base64_chars))
}

/// Raw RGB scaled down (area average, never up) so its long edge is at most `max_long_edge`, as PNG when its base64 fits
/// `max_base64_chars`, else as [`fit_screenshot`]'s halving JPEG.
pub fn fit_rgb_screenshot(image: &RgbImage, max_long_edge: i64, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
    let RgbImage { width, height, data } = image;
    if width.checked_mul(*height).and_then(|count| count.checked_mul(3)) != Some(data.len() as i64) {
        return Err(Error::new(format!("RGB data is {} bytes, not {width}×{height}×3", data.len())));
    }
    let long_edge = (*width).max(*height);
    let ratio = (max_long_edge as f64 / long_edge as f64).min(1.0);
    let scaled = |edge: i64| (round(edge as f64 * ratio) as i64).max(1);
    let fitted = if ratio < 1.0 { resize_area(image, scaled(*width), scaled(*height)) } else { image.clone() };
    let png = encode_png(&fitted)?;
    if base64_length(png.len()) <= max_base64_chars {
        return Ok(FittedScreenshot { mime_type: DeviceImageMimeType::Png, data: png, width: fitted.width, height: fitted.height });
    }
    Ok(jpeg_to_fit(&fitted, max_base64_chars))
}

/// The source indexes one output index covers and their (normalised) coverage.
struct AreaTap {
    from: usize,
    weights: Vec<f64>,
}

/// For each output index along one axis: what it covers.
fn area_taps(source: i64, target: i64) -> Vec<AreaTap> {
    let source = source as f64;
    let span = source / target as f64;
    let tap = |i: i64| {
        let lo = i as f64 * span;
        let hi = source.min((i + 1) as f64 * span);
        let (from, to) = (lo.floor() as usize, hi.ceil() as usize);
        AreaTap { from, weights: (from..to).map(|s| (hi.min((s + 1) as f64) - lo.max(s as f64)) / (hi - lo)).collect() }
    };
    (0..target).map(tap).collect()
}

/// Shrink to any size by area averaging (each output pixel is the mean of the source area it covers), rows then columns.
fn resize_area(image: &RgbImage, width: i64, height: i64) -> RgbImage {
    let columns = area_taps(image.width, width);
    let rows = area_taps(image.height, height);
    let (source_width, source_height, target_width) = (image.width as usize, image.height as usize, width as usize);
    // Single precision, as TS keeps it: the rounding below depends on it.
    let mut across = Vec::<f32>::with_capacity(target_width * source_height * 3);
    for y in 0..source_height {
        let row = y * source_width * 3;
        for AreaTap { from, weights } in &columns {
            let mut sums = [0.0_f64; 3];
            for (k, w) in weights.iter().enumerate() {
                let i = row + (from + k) * 3;
                for (sum, value) in sums.iter_mut().zip(&image.data[i..i + 3]) {
                    *sum += f64::from(*value) * w;
                }
            }
            across.extend(sums.map(|sum| sum as f32));
        }
    }
    let mut data = Vec::with_capacity(target_width * rows.len() * 3);
    for AreaTap { from, weights } in &rows {
        for x in 0..target_width {
            let mut sums = [0.0_f64; 3];
            for (k, w) in weights.iter().enumerate() {
                let i = ((from + k) * target_width + x) * 3;
                for (sum, value) in sums.iter_mut().zip(&across[i..i + 3]) {
                    *sum += f64::from(*value) * w;
                }
            }
            data.extend(sums.map(|sum| round(sum).min(255.0) as u8));
        }
    }
    RgbImage { width, height, data: data.into() }
}

/// zlib's default (6) takes about three times as long on a screen-sized image for about a quarter less output.
const PNG_DEFLATE_LEVEL: i32 = 4;

/// Encode RGB as an 8-bit truecolour PNG, each row with the filter whose output is smallest in absolute sum (libpng's heuristic).
fn encode_png(image: &RgbImage) -> rt::Result<Bytes> {
    let data = &image.data;
    let stride = image.width as usize * 3;
    let height = image.height as usize;
    let mut raw = Vec::with_capacity(height * (stride + 1));
    // The row as each filter writes it: none, sub, up, average, Paeth.
    let mut filtered: [Vec<u8>; 5] = std::array::from_fn(|_| vec![0; stride]);
    for y in 0..height {
        let row = y * stride;
        let mut sums = [0_u64; 5];
        for x in 0..stride {
            let value = i32::from(data[row + x]);
            let a = if x >= 3 { i32::from(data[row + x - 3]) } else { 0 };
            let b = if y > 0 { i32::from(data[row - stride + x]) } else { 0 };
            let c = if x >= 3 && y > 0 { i32::from(data[row - stride + x - 3]) } else { 0 };
            let outputs = [value, value - a, value - b, value - ((a + b) >> 1), value - paeth_predictor(a, b, c)];
            for (filter, output) in outputs.into_iter().enumerate() {
                let byte = (output & 0xff) as u8;
                filtered[filter][x] = byte;
                sums[filter] += if byte < 128 { u64::from(byte) } else { 256 - u64::from(byte) };
            }
        }
        // The first of the smallest.
        let best = (1..5).fold(0, |best, filter| if sums[filter] < sums[best] { filter } else { best });
        raw.push(best as u8);
        raw.extend_from_slice(&filtered[best]);
    }
    let mut png = PNG_SIGNATURE.to_vec();
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        png.extend((body.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(body);
        let crc = zlib::crc32(&png[start..]);
        png.extend(crc.to_be_bytes());
    };
    let mut header = [0; 13];
    header[..4].copy_from_slice(&(image.width as u32).to_be_bytes());
    header[4..8].copy_from_slice(&(image.height as u32).to_be_bytes());
    header[8] = 8; // bit depth
    header[9] = 2; // truecolour
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &zlib::deflate_sync(&raw, ZlibOptions::level(PNG_DEFLATE_LEVEL))?);
    chunk(b"IEND", &[]);
    Ok(png.into())
}

/// The fleet view's thumbnail quality.
const THUMBNAIL_JPEG_QUALITY: f64 = 60.0;

/// A PNG (or a JPEG passed through) as a JPEG at most `width` px wide (integer-factor box downscale; never upscaled).
pub fn thumbnail_jpeg(image: &Bytes, width: i64) -> rt::Result<Bytes> {
    if image.starts_with(&[0xff, 0xd8]) {
        return Ok(image.clone());
    }
    let decoded = decode_png(image)?;
    let factor = decoded.width.unsigned_abs().div_ceil(width.max(1).unsigned_abs()).max(1);
    Ok(encode_jpeg(&downscale(&decoded, factor as i64), THUMBNAIL_JPEG_QUALITY))
}

// ---------------------------------------------------------------------------
// Baseline JPEG encoder (ITU T.81, standard Annex K tables)
// ---------------------------------------------------------------------------

const ZIGZAG: [usize; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11, 18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52,
    54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34, 37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];

const LUMA_QUANT: [f64; 64] = [
    16.0, 11.0, 10.0, 16.0, 24.0, 40.0, 51.0, 61.0, 12.0, 12.0, 14.0, 19.0, 26.0, 58.0, 60.0, 55.0, 14.0, 13.0, 16.0, 24.0, 40.0, 57.0, 69.0, 56.0,
    14.0, 17.0, 22.0, 29.0, 51.0, 87.0, 80.0, 62.0, 18.0, 22.0, 37.0, 56.0, 68.0, 109.0, 103.0, 77.0, 24.0, 35.0, 55.0, 64.0, 81.0, 104.0, 113.0,
    92.0, 49.0, 64.0, 78.0, 87.0, 103.0, 121.0, 120.0, 101.0, 72.0, 92.0, 95.0, 98.0, 112.0, 100.0, 103.0, 99.0,
];

const CHROMA_QUANT: [f64; 64] = [
    17.0, 18.0, 24.0, 47.0, 99.0, 99.0, 99.0, 99.0, 18.0, 21.0, 26.0, 66.0, 99.0, 99.0, 99.0, 99.0, 24.0, 26.0, 56.0, 99.0, 99.0, 99.0, 99.0, 99.0,
    47.0, 66.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0,
    99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0, 99.0,
];

const AC_LUMA_SYMBOLS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
    0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
    0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

const AC_CHROMA_SYMBOLS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91,
    0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
    0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
    0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

const AAN_SCALE: [f64; 8] = [1.0, 1.387039845, 1.306562965, 1.175875602, 1.0, 0.785694958, 0.5411961, 0.275899379];

/// A Huffman table as DHT carries it: the code counts per length 1–16, then the symbols.
struct HuffmanSpec {
    counts: [u8; 16],
    symbols: &'static [u8],
}

const DC_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_LUMA: HuffmanSpec = HuffmanSpec { counts: [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0], symbols: &DC_SYMBOLS };
const AC_LUMA: HuffmanSpec = HuffmanSpec { counts: [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d], symbols: &AC_LUMA_SYMBOLS };
const DC_CHROMA: HuffmanSpec = HuffmanSpec { counts: [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0], symbols: &DC_SYMBOLS };
const AC_CHROMA: HuffmanSpec = HuffmanSpec { counts: [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77], symbols: &AC_CHROMA_SYMBOLS };

/// Symbol → (code, length); length 0: the table has no such symbol.
type HuffmanCodes = [(u32, u32); 256];

/// The table's codes, canonical (T.81 Annex C).
fn huffman_codes(spec: &HuffmanSpec) -> HuffmanCodes {
    let mut codes = [(0, 0); 256];
    let mut code = 0;
    let mut symbols = spec.symbols.iter();
    for (length, count) in (1..).zip(spec.counts) {
        for symbol in symbols.by_ref().take(count.into()) {
            codes[usize::from(*symbol)] = (code, length);
            code += 1;
        }
        code <<= 1;
    }
    codes
}

fn scaled_quant(base: &[f64; 64], quality: f64) -> [f64; 64] {
    let q = round(quality).clamp(1.0, 100.0);
    let scale = if q < 50.0 { 5000.0 / q } else { 200.0 - q * 2.0 };
    base.map(|value| ((value * scale + 50.0) / 100.0).floor().clamp(1.0, 255.0))
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    buffer: u32,
    count: u32,
}
impl BitWriter {
    /// The low `length` (at most 16) bits of `code`.
    fn write(&mut self, code: u32, length: u32) {
        self.buffer = (self.buffer << length) | (code & ((1 << length) - 1));
        self.count += length;
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.buffer >> self.count) as u8;
            self.bytes.push(byte);
            if byte == 0xff {
                self.bytes.push(0);
            }
        }
        self.buffer &= (1 << self.count) - 1;
    }

    /// Pad the last byte with 1 bits.
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            let missing = 8 - self.count;
            self.write((1 << missing) - 1, missing);
        }
        self.bytes
    }
}

/// Forward DCT (AAN) of one 8×8 block in place, then quantize into zigzag order.
#[expect(clippy::approx_constant, reason = "TS writes nine digits of 1/√2: the full constant could round a coefficient otherwise")]
fn dct_quantize(block: &mut [f64; 64], divisors: &[f64; 64], out: &mut [i32; 64]) {
    for (step, line) in [(1, 8), (8, 1)] {
        for i in 0..8 {
            let o = i * line;
            let d: [f64; 8] = std::array::from_fn(|k| block[o + k * step]);
            let tmp0 = d[0] + d[7];
            let tmp7 = d[0] - d[7];
            let tmp1 = d[1] + d[6];
            let tmp6 = d[1] - d[6];
            let tmp2 = d[2] + d[5];
            let tmp5 = d[2] - d[5];
            let tmp3 = d[3] + d[4];
            let tmp4 = d[3] - d[4];
            let tmp10 = tmp0 + tmp3;
            let tmp13 = tmp0 - tmp3;
            let tmp11 = tmp1 + tmp2;
            let tmp12 = tmp1 - tmp2;
            block[o] = tmp10 + tmp11;
            block[o + 4 * step] = tmp10 - tmp11;
            let z1 = (tmp12 + tmp13) * 0.707106781;
            block[o + 2 * step] = tmp13 + z1;
            block[o + 6 * step] = tmp13 - z1;
            let tmp10 = tmp4 + tmp5;
            let tmp11 = tmp5 + tmp6;
            let tmp12 = tmp6 + tmp7;
            let z5 = (tmp10 - tmp12) * 0.382683433;
            let z2 = 0.5411961 * tmp10 + z5;
            let z4 = 1.306562965 * tmp12 + z5;
            let z3 = tmp11 * 0.707106781;
            let z11 = tmp7 + z3;
            let z13 = tmp7 - z3;
            block[o + 5 * step] = z13 + z2;
            block[o + 3 * step] = z13 - z2;
            block[o + step] = z11 + z4;
            block[o + 7 * step] = z11 - z4;
        }
    }
    for i in 0..64 {
        out[ZIGZAG[i]] = round(block[i] * divisors[i]) as i32;
    }
}

/// A table in zigzag order, as DQT stores it.
fn zigzag(natural: &[f64; 64]) -> [f64; 64] {
    let mut table = [0.0; 64];
    for i in 0..64 {
        table[ZIGZAG[i]] = natural[i];
    }
    table
}

fn divisors_for(table: &[f64; 64]) -> [f64; 64] {
    std::array::from_fn(|i| 1.0 / (table[ZIGZAG[i]] * AAN_SCALE[i >> 3] * AAN_SCALE[i & 7] * 8.0))
}

/// The bits a value takes, and the value as JPEG writes it (a negative one less one, in that many bits).
fn magnitude_bits(value: i32) -> (u32, u32) {
    let size = 32 - value.unsigned_abs().leading_zeros();
    (size, (if value < 0 { value + (1 << size) - 1 } else { value }) as u32)
}

/// One colour component of a scan: its tables and its last DC value.
struct Component<'a> {
    divisors: [f64; 64],
    dc: &'a HuffmanCodes,
    ac: &'a HuffmanCodes,
    previous: i32,
}
impl Component<'_> {
    fn encode_block(&mut self, block: &mut [f64; 64], bits: &mut BitWriter) {
        let mut put = |(code, length): (u32, u32)| bits.write(code, length);
        let mut quantized = [0; 64];
        dct_quantize(block, &self.divisors, &mut quantized);
        let (size, value) = magnitude_bits(quantized[0] - self.previous);
        self.previous = quantized[0];
        put(self.dc[size as usize]);
        put((value, size));
        let mut run = 0_usize;
        for coefficient in &quantized[1..] {
            if *coefficient == 0 {
                run += 1;
                continue;
            }
            while run >= 16 {
                put(self.ac[0xf0]);
                run -= 16;
            }
            let (size, value) = magnitude_bits(*coefficient);
            put(self.ac[(run << 4) | size as usize]);
            put((value, size));
            run = 0;
        }
        if run > 0 {
            put(self.ac[0x00]);
        }
    }
}

/// Encode RGB as a baseline JPEG (4:4:4).
fn encode_jpeg(image: &RgbImage, quality: f64) -> Bytes {
    let (width, height, data) = (image.width, image.height, &image.data);
    let luma = zigzag(&scaled_quant(&LUMA_QUANT, quality));
    let chroma = zigzag(&scaled_quant(&CHROMA_QUANT, quality));
    let [dc_luma, ac_luma, dc_chroma, ac_chroma] = [DC_LUMA, AC_LUMA, DC_CHROMA, AC_CHROMA].map(|spec| huffman_codes(&spec));
    let mut y_component = Component { divisors: divisors_for(&luma), dc: &dc_luma, ac: &ac_luma, previous: 0 };
    let mut cb_component = Component { divisors: divisors_for(&chroma), dc: &dc_chroma, ac: &ac_chroma, previous: 0 };
    let mut cr_component = Component { divisors: divisors_for(&chroma), dc: &dc_chroma, ac: &ac_chroma, previous: 0 };

    let mut bits = BitWriter::default();
    let (mut y_block, mut cb_block, mut cr_block) = ([0.0; 64], [0.0; 64], [0.0; 64]);
    for by in (0..height).step_by(8) {
        for bx in (0..width).step_by(8) {
            for y in 0..8 {
                let row = (by + y).min(height - 1);
                for x in 0..8 {
                    let column = (bx + x).min(width - 1);
                    let p = ((row * width + column) * 3) as usize;
                    let [r, g, b] = [data[p], data[p + 1], data[p + 2]].map(f64::from);
                    let i = (y * 8 + x) as usize;
                    y_block[i] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    cb_block[i] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                    cr_block[i] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                }
            }
            y_component.encode_block(&mut y_block, &mut bits);
            cb_component.encode_block(&mut cb_block, &mut bits);
            cr_component.encode_block(&mut cr_block, &mut bits);
        }
    }

    let mut jpeg: Vec<u8> = vec![0xff, 0xd8];
    // APP0 JFIF 1.1, no density.
    jpeg.extend([0xff, 0xe0, 0, 16, 0x4a, 0x46, 0x49, 0x46, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
    jpeg.extend([0xff, 0xdb, 0, 132, 0]);
    jpeg.extend(luma.map(|value| value as u8));
    jpeg.push(1);
    jpeg.extend(chroma.map(|value| value as u8));
    jpeg.extend([0xff, 0xc0, 0, 17, 8, (height >> 8) as u8, height as u8, (width >> 8) as u8, width as u8, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    let tables = [(0x00, DC_LUMA), (0x10, AC_LUMA), (0x01, DC_CHROMA), (0x11, AC_CHROMA)];
    let dht_length = 2 + tables.iter().map(|(_, spec)| 17 + spec.symbols.len()).sum::<usize>();
    jpeg.extend([0xff, 0xc4, (dht_length >> 8) as u8, dht_length as u8]);
    for (class, spec) in tables {
        jpeg.push(class);
        jpeg.extend(spec.counts);
        jpeg.extend_from_slice(spec.symbols);
    }
    jpeg.extend([0xff, 0xda, 0, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    jpeg.extend(bits.finish());
    jpeg.extend([0xff, 0xd9]);
    jpeg.into()
}

#[cfg(test)]
#[path = "screenshot_image_test.rs"]
mod screenshot_image_test;
