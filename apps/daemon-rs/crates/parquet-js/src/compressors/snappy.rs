//! Snappy as hysnappy reads it, which is Google's decoder in WebAssembly.
use super::MAX_OUTPUT;
use rt_core::{Error, Result};

/// `hysnappy`: the length in the data rules, and `output_length` cuts or pads what it gives.
pub(super) fn hysnappy(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    if output_length > MAX_OUTPUT as i64 {
        return Err(Error::type_error("WebAssembly.Memory.grow(): Argument 0 must be in the unsigned long range"));
    }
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
