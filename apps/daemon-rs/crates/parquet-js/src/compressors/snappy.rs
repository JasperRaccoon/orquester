//! Snappy: hyparquet's own reader (`snappy.js`), and hysnappy's, which is Google's decoder in WebAssembly.
use super::output;
use rt_core::{Error, Result};

/// `snappyUncompress(input, new Uint8Array(outputLength))`, used when no compressors are given.
pub(crate) fn snappy_uncompress(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let fail = |message: &str| Err(Error::new(message));
    let mut out = output(output_length)?;
    let size = input.len();
    let (mut pos, mut at) = (0usize, 0usize);
    while let Some(c) = input.get(pos) {
        pos += 1;
        if *c < 128 {
            break;
        }
    }
    if !out.is_empty() && pos >= size {
        return fail("invalid snappy length header");
    }
    let little = |pos: usize, n: usize| input.iter().skip(pos).take(n).rev().fold(0u32, |v, b| v << 8 | u32::from(*b));
    while let Some(&c) = input.get(pos) {
        pos += 1;
        if pos >= size {
            return fail("missing eof marker");
        }
        if c & 3 == 0 {
            let mut length = i64::from(c >> 2) + 1;
            if length > 60 {
                if pos + 3 >= size {
                    return fail("snappy error literal pos + 3 >= inputLength");
                }
                let bytes = length as usize - 60;
                length = i64::from(little(pos, bytes) as i32) + 1;
                pos += bytes;
            }
            if pos as i64 + length > size as i64 {
                return fail("snappy error literal exceeds input length");
            }
            // A negative length moves both positions back in JS, for ever; nothing real does that.
            let length = usize::try_from(length).map_err(|_| Error::new("snappy error literal exceeds input length"))?;
            for i in 0..length {
                if let (Some(to), Some(from)) = (out.get_mut(at + i), input.get(pos + i)) {
                    *to = *from;
                }
            }
            pos += length;
            at += length;
            continue;
        }
        let bytes = match c & 3 {
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if pos + bytes > size {
            return fail("snappy error end of input");
        }
        let raw = i64::from(little(pos, bytes) as i32);
        pos += bytes;
        let (length, offset) = if bytes == 1 { (usize::from(c >> 2 & 7) + 4, raw + (i64::from(c >> 5) << 8)) } else { (usize::from(c >> 2) + 1, raw) };
        if offset == 0 {
            return fail(&format!("invalid offset {offset} pos {pos} inputLength {size}"));
        }
        if offset > at as i64 {
            return fail("cannot copy from before start of buffer");
        }
        for i in at..at + length {
            let from = usize::try_from(i as i64 - offset).ok().and_then(|f| out.get(f)).copied().unwrap_or(0);
            if let Some(to) = out.get_mut(i) {
                *to = from;
            }
        }
        at += length;
    }
    if at != out.len() { fail("premature end of input") } else { Ok(out) }
}

/// `hysnappy`: the length in the data rules, and `output_length` cuts or pads what it gives.
pub(super) fn hysnappy(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let header = || Error::new("invalid snappy length header");
    let broken = || Error::new("missing eof marker");
    let mut expected = 0u32;
    let mut pos = 0;
    loop {
        let c = *input.get(pos).ok_or_else(header)?;
        expected |= u32::from(c & 0x7f).wrapping_shl(7 * pos as u32);
        pos += 1;
        if c < 128 {
            break;
        }
        if pos == 5 {
            return Err(header());
        }
    }
    let expected = expected as usize;
    let mut out: Vec<u8> = Vec::with_capacity(expected.min(input.len().saturating_mul(32)));
    while let Some(&c) = input.get(pos) {
        let extra = match c & 3 {
            0 if c >= 240 => usize::from(c >> 2) - 59,
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let trailer = input.get(pos + 1..pos + 1 + extra).ok_or_else(broken)?;
        let trailer = trailer.iter().rev().fold(0u32, |v, b| v << 8 | u32::from(*b)) as usize;
        pos += 1 + extra;
        let (length, offset) = match c & 3 {
            0 => (if extra > 0 { (trailer + 1) & 0xffff_ffff } else { usize::from(c >> 2) + 1 }, None),
            1 => (usize::from(c >> 2 & 7) + 4, Some(trailer | usize::from(c >> 5) << 8)),
            _ => (usize::from(c >> 2) + 1, Some(trailer)),
        };
        match offset {
            None => {
                let literal = input.get(pos..pos + length).ok_or_else(broken)?;
                if expected - out.len() < length {
                    return Err(broken());
                }
                out.extend_from_slice(literal);
                pos += length;
            }
            Some(offset) => {
                if offset == 0 || offset > out.len() || expected - out.len() < length {
                    return Err(broken());
                }
                for i in out.len() - offset..out.len() - offset + length {
                    out.push(out[i]);
                }
            }
        }
    }
    if out.len() != expected {
        return Err(Error::new("premature end of input"));
    }
    let length = if output_length < 0 { (out.len() as i64 + output_length).max(0) } else { output_length };
    out.resize(length as usize, 0);
    Ok(out)
}
