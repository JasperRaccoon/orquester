//! Page codecs (`hyparquet-compressors`), each with the leniency and the error text of the original.
use rt_core::{Error, Result};

mod brotli;
mod brotli_huffman;
mod brotli_tables;
mod gzip;
mod lz4;
pub(crate) mod snappy;
mod zstd;

/// `(input, output_length)` to the page.
pub type Decompressor = fn(&[u8], i64) -> Result<Vec<u8>>;
/// A codec's name to its decompressor.
pub type Compressors = fn(&str) -> Option<Decompressor>;

/// `compressors`: SNAPPY, GZIP, BROTLI, ZSTD, LZ4, LZ4_RAW.
pub fn compressors(codec: &str) -> Option<Decompressor> {
    Some(match codec {
        "SNAPPY" => snappy::hysnappy,
        "GZIP" => gzip::decompress_gzip,
        "BROTLI" => brotli::decompress_brotli,
        "ZSTD" => zstd::decompress_zstd,
        "LZ4" => lz4::decompress_lz4,
        "LZ4_RAW" => lz4::decompress_lz4_raw,
        _ => return None,
    })
}

/// No page is larger: thrift holds its size in 31 bits.
pub(crate) const MAX_OUTPUT: usize = i32::MAX as usize;

/// `new Uint8Array(length)`.
fn output(length: i64) -> Result<Vec<u8>> {
    if (0..=MAX_OUTPUT as i64).contains(&length) { Ok(vec![0; length as usize]) } else { Err(crate::reader::bad_length(length)) }
}
/// What `TypedArray.set` throws past the end.
fn set_outside() -> Error {
    Error::range_error("offset is out of bounds")
}
/// `input[at]` in an integer expression: 0 outside.
fn byte(input: &[u8], at: i64) -> i32 {
    usize::try_from(at).ok().and_then(|at| input.get(at)).copied().map_or(0, i32::from)
}
/// `array.subarray(start, end)`'s bounds: negative from the end, clamped.
fn subarray(length: usize, start: i64, end: i64) -> std::ops::Range<usize> {
    let length = length as i64;
    let at = |n: i64| if n < 0 { (length + n).max(0) } else { n.min(length) };
    let (start, end) = (at(start), at(end));
    start as usize..end.max(start) as usize
}
