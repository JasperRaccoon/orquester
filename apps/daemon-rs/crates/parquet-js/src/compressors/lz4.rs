//! LZ4 blocks, bare or in Hadoop's framing (`lz4.js`).
use super::{byte, output, set_outside, subarray};
use rt_core::{Error, Result};

const NOT_HADOOP: &str = "lz4 not hadoop";

/// `decompressLz4`: Hadoop's framed blocks, or a bare one when the frames do not add up.
pub(super) fn decompress_lz4(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let mut out = output(output_length)?;
    match hadoop(input, &mut out) {
        Ok(()) => {}
        Err(e) if e.message() == NOT_HADOOP => {
            lz4_basic(input, &mut out, 0)?;
        }
        Err(e) => return Err(e),
    }
    Ok(out)
}
fn hadoop(input: &[u8], out: &mut [u8]) -> Result<()> {
    let not_hadoop = || Error::new(NOT_HADOOP);
    let (mut i, mut o) = (0i64, 0i64);
    let size = input.len() as i64;
    while i < size - 8 {
        let big = |at: i64| i64::from(byte(input, at) << 24 | byte(input, at + 1) << 16 | byte(input, at + 2) << 8 | byte(input, at + 3));
        let (expected_output, expected_input) = (big(i), big(i + 4));
        i += 8;
        if size - i < expected_input || (out.len() as i64) < expected_output {
            return Err(not_hadoop());
        }
        let chunk = lz4_basic(&input[subarray(input.len(), i, i + expected_input)], out, o)?;
        // A negative size that adds up would go back over the same frame for ever.
        if chunk != Some(expected_output) || expected_input < 0 {
            return Err(not_hadoop());
        }
        i += expected_input;
        o += expected_output;
        if i == size {
            return Ok(());
        }
    }
    if i < size { Err(not_hadoop()) } else { Ok(()) }
}

/// `decompressLz4Raw`: one bare block.
pub(super) fn decompress_lz4_raw(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let mut out = output(output_length)?;
    lz4_basic(input, &mut out, 0)?;
    Ok(out)
}

/// Bytes written at `start`; `None` when the input ended inside a length, as JS's `NaN`.
fn lz4_basic(input: &[u8], out: &mut [u8], start: i64) -> Result<Option<i64>> {
    let mut at = start;
    let mut i = 0i64;
    let size = input.len() as i64;
    let out_of_range = |offset: i32| Error::new(format!("lz4 offset out of range {offset}"));
    // A length of 15 goes on in the bytes that follow; `None` past the input.
    let extend = |mut length: i64, i: &mut i64| {
        if length == 15 {
            loop {
                let more = i64::from(*input.get(usize::try_from(*i).ok()?)?);
                *i += 1;
                length += more;
                if more != 255 {
                    break;
                }
            }
        }
        Some(length)
    };
    while i < size {
        let token = byte(input, i);
        i += 1;
        let literals = i64::from(token >> 4);
        if literals != 0 {
            let Some(literals) = extend(literals, &mut i) else {
                return if at > out.len() as i64 { Err(set_outside()) } else { Err(out_of_range(0)) };
            };
            let literal = &input[subarray(input.len(), i, i + literals)];
            if at + literal.len() as i64 > out.len() as i64 {
                return Err(set_outside());
            }
            out[at as usize..at as usize + literal.len()].copy_from_slice(literal);
            at += literals;
            i += literals;
            if i >= size {
                return Ok(Some(at - start));
            }
        }
        let offset = byte(input, i) | byte(input, i + 1) << 8;
        i += 2;
        if offset == 0 || i64::from(offset) > at {
            return Err(out_of_range(offset));
        }
        // The original adds the minimum of 4 before it looks for the full nibble, so it misreads every match of 19
        // bytes or more: most LZ4 files fail in it, and here, with the error above.
        let Some(length) = extend(i64::from(token & 0xf) + 4, &mut i) else {
            // `len < NaN` copies nothing, and the input is over.
            return Ok(Some(at - start));
        };
        for to in at..at + length {
            let from = out.get((to - i64::from(offset)) as usize).copied().unwrap_or(0);
            match out.get_mut(to as usize) {
                Some(to) => *to = from,
                None => break,
            }
        }
        at += length;
    }
    Ok(Some(at - start))
}
