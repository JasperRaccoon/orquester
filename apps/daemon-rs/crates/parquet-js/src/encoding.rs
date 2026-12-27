//! Value encodings (`plain.js`, `encoding.js`, `delta.js`).
use crate::decoded::Decoded;
use crate::reader::{Reader, array_length, bad_array, bad_length, outside};
use crate::thrift::{read_var_int, read_zigzag_big};
use crate::value::Value;
use bytes::Bytes;
use rt_core::{Error, Result};

fn chunks<const N: usize, T>(bytes: &[u8], from: fn([u8; N]) -> T) -> Vec<T> {
    bytes.as_chunks::<N>().0.iter().map(|b| from(*b)).collect()
}

/// `count` PLAIN values.
pub(crate) fn read_plain(reader: &mut Reader, kind: Option<&str>, count: i64, fixed_length: Option<i64>) -> Result<Decoded> {
    if count == 0 {
        return Ok(Decoded::Values(Vec::new()));
    }
    Ok(match kind {
        Some("BOOLEAN") => {
            let mut values = Vec::with_capacity(array_length(count)?.min(1 << 20));
            for i in 0..count {
                values.push(Value::Bool(reader.u8_at(reader.offset + i / 8)? & 1 << (i % 8) != 0));
            }
            reader.offset += (count + 7) / 8;
            Decoded::Values(values)
        }
        Some("INT32") => Decoded::I32(chunks(&reader.values(count, 4)?, i32::from_le_bytes)),
        Some("INT64") => Decoded::I64(chunks(&reader.values(count, 8)?, i64::from_le_bytes)),
        Some("INT96") => {
            let mut values = Vec::with_capacity(array_length(count)?.min(1 << 20));
            for _ in 0..count {
                let low = i64::from_le_bytes(reader.read()?);
                let high = i32::from_le_bytes(reader.read()?);
                values.push(Value::BigInt(i128::from(high) << 64 | i128::from(low)));
            }
            Decoded::Values(values)
        }
        Some("FLOAT") => Decoded::F32(chunks(&reader.values(count, 4)?, f32::from_le_bytes)),
        Some("DOUBLE") => Decoded::F64(chunks(&reader.values(count, 8)?, f64::from_le_bytes)),
        Some("BYTE_ARRAY") => {
            let mut values = Vec::with_capacity(array_length(count)?.min(1 << 20));
            for _ in 0..count {
                let length = reader.u32()?;
                values.push(reader.bytes(length.into())?);
            }
            Decoded::Bytes(values)
        }
        Some("FIXED_LEN_BYTE_ARRAY") => {
            let length = fixed_length.filter(|l| *l != 0).ok_or_else(|| Error::new("parquet missing fixed length"))?;
            let mut values = Vec::with_capacity(array_length(count)?.min(1 << 20));
            for _ in 0..count {
                values.push(reader.bytes(length)?);
            }
            Decoded::Bytes(values)
        }
        _ => return Err(Error::new(format!("parquet unhandled type: {}", kind.unwrap_or("undefined")))),
    })
}

/// `length` values of the run-length / bit-packed hybrid, `encoded` bytes long (or prefixed with their length).
/// More come back when the last run goes past `length`, as in JS.
pub(crate) fn read_rle_bit_packed_hybrid(reader: &mut Reader, width: u32, length: usize, encoded: Option<i64>) -> Result<Vec<i32>> {
    let encoded = match encoded {
        Some(n) => n,
        None => reader.u32()?.into(),
    };
    let start = reader.offset;
    let mut output = Vec::with_capacity(length.min(1 << 20));
    while output.len() < length {
        let header = read_var_int(reader)?;
        if header & 1 != 0 {
            read_bit_packed(reader, header, width, &mut output, length)?;
        } else {
            let count = (header as u32 >> 1) as usize;
            let mut value = 0i32;
            for i in 0..width.div_ceil(8) {
                value |= i32::from(reader.u8()?).wrapping_shl(i * 8);
            }
            if count > length + (1 << 24) {
                return Err(bad_array());
            }
            output.resize(output.len() + count, value);
        }
    }
    reader.offset = start + encoded;
    Ok(output)
}

fn read_bit_packed(reader: &mut Reader, header: i32, width: u32, output: &mut Vec<i32>, length: usize) -> Result<()> {
    // A negative count counts down past zero in JS: all of the page, and an error at its end.
    let mut count = i64::from(header >> 1 << 3);
    if count < 0 {
        count = i64::MAX;
    }
    let mask = 1i32.wrapping_shl(width).wrapping_sub(1);
    let mut data = 0i32;
    if reader.offset < reader.length {
        data = reader.u8()?.into();
    } else if mask != 0 {
        return Err(Error::new(format!("parquet bitpack offset {} out of range", reader.offset)));
    }
    if width == 0 {
        output.resize(length.min(output.len().saturating_add(count.min(i64::from(i32::MAX)) as usize)).max(output.len()), 0);
        return Ok(());
    }
    let (mut left, mut right) = (8u32, 0u32);
    while count > 0 {
        if right > 8 {
            right -= 8;
            left -= 8;
            data = (data as u32 >> 8) as i32;
        } else if left - right < width {
            data |= i32::from(reader.u8()?).wrapping_shl(left);
            left += 8;
        } else {
            if output.len() < length {
                output.push(data.wrapping_shr(right) & mask);
            }
            count -= 1;
            right += width;
        }
    }
    Ok(())
}

pub(crate) fn byte_stream_split(reader: &mut Reader, count: i64, kind: Option<&str>, type_length: Option<i64>) -> Result<Decoded> {
    let width = match kind {
        Some("INT32" | "FLOAT") => 4,
        Some("INT64" | "DOUBLE") => 8,
        Some("FIXED_LEN_BYTE_ARRAY") => type_length.filter(|l| *l != 0).ok_or_else(|| Error::new("parquet byteWidth missing type_length"))?,
        _ => return Err(Error::new(format!("parquet unsupported type: {}", kind.unwrap_or("undefined")))),
    };
    let size = count.saturating_mul(width);
    if size < 0 {
        return Err(bad_length(size));
    }
    if reader.offset.saturating_add(size) > reader.length {
        return Err(outside());
    }
    let split = reader.bytes(size)?;
    let (count, width) = (count as usize, width as usize);
    let mut bytes = vec![0u8; split.len()];
    for (b, plane) in split.chunks_exact(count.max(1)).enumerate() {
        for (i, byte) in plane.iter().enumerate() {
            bytes[i * width + b] = *byte;
        }
    }
    Ok(match kind {
        Some("FLOAT") => Decoded::F32(chunks(&bytes, f32::from_le_bytes)),
        Some("DOUBLE") => Decoded::F64(chunks(&bytes, f64::from_le_bytes)),
        Some("INT32") => Decoded::I32(chunks(&bytes, i32::from_le_bytes)),
        Some("INT64") => Decoded::I64(chunks(&bytes, i64::from_le_bytes)),
        _ => {
            let bytes = Bytes::from(bytes);
            Decoded::Bytes((0..count).map(|i| bytes.slice(i * width..(i + 1) * width)).collect())
        }
    })
}

/// DELTA_BINARY_PACKED, as int64: an int32 column keeps the low half.
pub(crate) fn delta_binary_unpack(reader: &mut Reader, count: i64) -> Result<Vec<i64>> {
    let length = usize::try_from(count).ok().filter(|_| array_length(count).is_ok()).ok_or_else(|| bad_length(count))?;
    let block_size = read_var_int(reader)?;
    let miniblocks = read_var_int(reader)?;
    read_var_int(reader)?;
    let mut value = read_zigzag_big(reader)? as i64;
    let mut output = Vec::with_capacity(length.min(1 << 20));
    if length > 0 {
        output.push(value);
    }
    let per_miniblock = f64::from(block_size) / f64::from(miniblocks);
    while output.len() < length {
        let min_delta = read_zigzag_big(reader)? as i64;
        if miniblocks < 0 {
            return Err(bad_length(miniblocks.into()));
        }
        let mut widths = Vec::new();
        for _ in 0..miniblocks {
            widths.push(reader.u8()?);
        }
        for width in widths {
            if output.len() >= length {
                break;
            }
            if width == 0 {
                let mut j = 0.0;
                while j < per_miniblock && output.len() < length {
                    value = value.wrapping_add(min_delta);
                    output.push(value);
                    j += 1.0;
                }
                continue;
            }
            let width = u32::from(width);
            let mask = 1u128.checked_shl(width).map_or(u128::MAX, |bit| bit - 1);
            let (mut position, mut remaining) = (0u32, per_miniblock);
            while remaining != 0.0 && output.len() < length {
                let mut bits = u128::from(reader.u8_at(reader.offset)?) >> position & mask;
                position += width;
                while position >= 8 {
                    position -= 8;
                    reader.offset += 1;
                    if position != 0 {
                        bits |= u128::from(reader.u8_at(reader.offset)?).checked_shl(width - position).unwrap_or(0) & mask;
                    }
                }
                value = value.wrapping_add(min_delta.wrapping_add(bits as i64));
                output.push(value);
                remaining -= 1.0;
            }
            if remaining != 0.0 {
                reader.offset += ((remaining * f64::from(width) + f64::from(position)) / 8.0).ceil() as i64;
            }
        }
    }
    Ok(output)
}

pub(crate) fn delta_length_byte_array(reader: &mut Reader, count: i64) -> Result<Decoded> {
    let lengths = delta_binary_unpack(reader, count)?;
    Ok(Decoded::Bytes(lengths.into_iter().map(|n| reader.bytes((n as i32).into())).collect::<Result<_>>()?))
}

pub(crate) fn delta_byte_array(reader: &mut Reader, count: i64) -> Result<Decoded> {
    let prefixes = delta_binary_unpack(reader, count)?;
    let suffixes = delta_binary_unpack(reader, count)?;
    let mut output: Vec<Bytes> = Vec::with_capacity(prefixes.len());
    for (prefix, suffix) in prefixes.into_iter().zip(suffixes) {
        let (prefix, length) = (i64::from(prefix as i32), i64::from(suffix as i32));
        let suffix = reader.bytes(length)?;
        if prefix == 0 {
            output.push(suffix);
            continue;
        }
        let size = usize::try_from(prefix + length).map_err(|_| bad_length(prefix + length))?;
        let previous = output.last().ok_or_else(|| crate::reader::undefined_read("subarray"))?;
        let prefix = usize::try_from(prefix).map_err(|_| Error::range_error("offset is out of bounds"))?;
        if prefix > crate::compressors::MAX_OUTPUT {
            return Err(bad_length(size as i64));
        }
        let mut whole = vec![0; size];
        let kept = &previous[..prefix.min(previous.len())];
        whole[..kept.len()].copy_from_slice(kept);
        whole[prefix..].copy_from_slice(&suffix);
        output.push(whole.into());
    }
    Ok(Decoded::Bytes(output))
}
