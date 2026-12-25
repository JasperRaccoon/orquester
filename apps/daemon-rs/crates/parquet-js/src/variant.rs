//! VARIANT columns (`variant.js`).
use crate::convert::{date_from_days, pow10, timestamp};
use crate::reader::{MAX_DEPTH, Reader, bad_array, decode, null_read, too_deep, undefined_read};
use crate::value::{Object, Value};
use bytes::Bytes;
use rt_core::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

type Dictionary = Rc<Vec<Rc<str>>>;

/// Decodes the `{ metadata, value, typed_value }` structs in a column.
pub(crate) fn decode_variant_column(value: Value) -> Result<Value> {
    let object = match &value {
        Value::Array(items) => return Ok(Value::array(items.iter().cloned().map(decode_variant_column).collect::<Result<_>>()?)),
        Value::Null => return Err(Error::type_error("Cannot use 'in' operator to search for 'metadata' in null")),
        Value::Object(object) if object.has("metadata") => object,
        _ => return Ok(value),
    };
    let dictionary = match object.get("metadata") {
        Value::Bytes(bytes) => parse_metadata(bytes)?,
        Value::Null => return Err(null_read("buffer")),
        _ => return Err(undefined_read("buffer")),
    };
    let when = |value: &Value, read: &dyn Fn(&Value) -> Result<Value>| if value.is_truthy() { read(value) } else { Ok(value.clone()) };
    let shredded = when(object.get("typed_value"), &|v| decode_typed_value(v, &dictionary))?;
    let binary = when(object.get("value"), &|v| read_bytes(v, &dictionary))?;
    if shredded.is_truthy() && binary.is_truthy() {
        // `{ ...binary, ...shredded }`.
        let mut entries: Vec<(String, Value)> = Vec::new();
        for part in [&binary, &shredded] {
            match part {
                Value::Object(o) => entries.extend(o.iter().map(|(k, v)| (k.to_string(), v.clone()))),
                Value::Array(a) => entries.extend(a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone()))),
                Value::String(s) => entries.extend(s.chars().enumerate().map(|(i, c)| (i.to_string(), Value::string(c.to_string())))),
                Value::Bytes(b) => entries.extend(b.iter().enumerate().map(|(i, b)| (i.to_string(), Value::Number((*b).into())))),
                _ => {}
            }
        }
        return Ok(Value::object(Object::from_entries(entries)));
    }
    Ok(if shredded.is_nullish() { binary } else { shredded })
}

fn read_bytes(value: &Value, dictionary: &Dictionary) -> Result<Value> {
    let Value::Bytes(bytes) = value else { return Err(undefined_read("buffer")) };
    read_variant(&mut Reader::new(Bytes::copy_from_slice(bytes)), dictionary, 0)
}

fn decode_typed_value(value: &Value, dictionary: &Dictionary) -> Result<Value> {
    match value {
        Value::Object(object) => {
            if !object.get("typed_value").is_nullish() {
                return decode_typed_value(object.get("typed_value"), dictionary);
            }
            if let bytes @ Value::Bytes(_) = object.get("value") {
                return read_bytes(bytes, dictionary);
            }
            if object.has("typed_value") || object.has("value") {
                return Ok(Value::Null);
            }
            let known = object.iter().filter(|(key, _)| dictionary.iter().any(|d| **d == **key));
            Ok(Value::object(Object::from_entries(known.map(|(k, v)| Ok((k, decode_typed_value(v, dictionary)?))).collect::<Result<_>>()?)))
        }
        Value::Bytes(_) => read_bytes(value, dictionary),
        Value::Array(items) => Ok(Value::array(items.iter().map(|v| decode_typed_value(v, dictionary)).collect::<Result<_>>()?)),
        _ => Ok(value.clone()),
    }
}

/// The metadata's names. The last one read is kept: rows mostly share it.
fn parse_metadata(bytes: &Rc<[u8]>) -> Result<Dictionary> {
    thread_local!(static LAST: RefCell<Option<(Rc<[u8]>, Dictionary)>> = const { RefCell::new(None) });
    if let Some(known) = LAST.with_borrow(|last| last.as_ref().filter(|(b, _)| b == bytes).map(|(_, d)| d.clone())) {
        return Ok(known);
    }
    let mut reader = Reader::new(Bytes::copy_from_slice(bytes));
    let header = reader.u8()?;
    let version = header & 0x0f;
    if version != 1 {
        return Err(Error::new(format!("parquet unsupported variant metadata version: {version}")));
    }
    let width = (header >> 6 & 0x3) + 1;
    let size = read_unsigned(&mut reader, width)?;
    let offsets = read_offsets(&mut reader, size, width)?;
    let base = reader.offset;
    let mut names = Vec::new();
    for pair in offsets.windows(2) {
        reader.offset = base + i64::from(pair[0]);
        names.push(decode(&reader.bytes(i64::from(pair[1]) - i64::from(pair[0]))?));
    }
    let names = Rc::new(names);
    LAST.set(Some((bytes.clone(), names.clone())));
    Ok(names)
}

fn read_unsigned(reader: &mut Reader, width: u8) -> Result<i32> {
    let mut value = 0;
    for i in 0..width {
        value |= i32::from(reader.u8()?) << (i * 8);
    }
    Ok(value)
}
/// `size + 1` offsets.
fn read_offsets(reader: &mut Reader, size: i32, width: u8) -> Result<Vec<i32>> {
    if size < -1 {
        return Err(bad_array());
    }
    (0..=size).map(|_| read_unsigned(reader, width)).collect()
}

fn read_variant(reader: &mut Reader, dictionary: &Dictionary, depth: usize) -> Result<Value> {
    if depth > MAX_DEPTH {
        return Err(too_deep());
    }
    let byte = reader.u8()?;
    let header = byte >> 2;
    match byte & 0x3 {
        0 => read_primitive(reader, header),
        1 => Ok(Value::String(decode(&reader.bytes(header.into())?))),
        2 => {
            let (offset_width, id_width) = ((header & 0x3) + 1, (header >> 2 & 0x3) + 1);
            let size = if header >> 4 & 1 != 0 { read_unsigned(reader, 4)? } else { reader.u8()?.into() };
            if size < 0 {
                return Err(bad_array());
            }
            let ids = (0..size).map(|_| read_unsigned(reader, id_width)).collect::<Result<Vec<_>>>()?;
            let offsets = read_offsets(reader, size, offset_width)?;
            let items = read_items(reader, &offsets, dictionary, depth)?;
            let name = |id: &i32| usize::try_from(*id).ok().and_then(|i| dictionary.get(i)).map_or("undefined", |n| n);
            Ok(Value::object(Object::from_entries(ids.iter().map(name).zip(items).collect())))
        }
        _ => {
            let size = read_unsigned(reader, if header >> 2 & 1 != 0 { 4 } else { 1 })?;
            if size < 0 {
                return Err(bad_array());
            }
            let offsets = read_offsets(reader, size, (header & 0x3) + 1)?;
            Ok(Value::array(read_items(reader, &offsets, dictionary, depth)?))
        }
    }
}
/// The values at all offsets but the last, which is where they end.
fn read_items(reader: &mut Reader, offsets: &[i32], dictionary: &Dictionary, depth: usize) -> Result<Vec<Value>> {
    let base = reader.offset;
    let (end, starts) = offsets.split_last().unwrap_or((&0, &[]));
    let mut items = Vec::with_capacity(starts.len());
    for offset in starts {
        reader.offset = base + i64::from(*offset);
        items.push(read_variant(reader, dictionary, depth + 1)?);
    }
    reader.offset = base + i64::from(*end);
    Ok(items)
}

fn read_primitive(reader: &mut Reader, kind: u8) -> Result<Value> {
    let int64 = |reader: &mut Reader| reader.read().map(|b| i128::from(i64::from_le_bytes(b)));
    Ok(match kind {
        0 => Value::Null,
        1 => Value::Bool(true),
        2 => Value::Bool(false),
        3 => Value::Number((reader.u8()? as i8).into()),
        4 => Value::Number(i16::from_le_bytes(reader.read()?).into()),
        5 => Value::Number(i32::from_le_bytes(reader.read()?).into()),
        6 | 17 => Value::BigInt(int64(reader)?),
        7 => Value::Number(f64::from_le_bytes(reader.read()?)),
        8..=10 => {
            let scale = reader.u8()?;
            let unscaled = match kind {
                8 => i32::from_le_bytes(reader.read()?).into(),
                9 => int64(reader)?,
                _ => i128::from_le_bytes(reader.read()?),
            };
            Value::Number(unscaled as f64 * pow10(-i64::from(scale)))
        }
        11 => date_from_days(i32::from_le_bytes(reader.read()?).into()),
        12 | 13 => timestamp(int64(reader)?, Some("MICROS")),
        14 => Value::Number(f32::from_le_bytes(reader.read()?).into()),
        15 | 16 => {
            let length = reader.u32()?;
            let bytes = reader.bytes(length.into())?;
            if kind == 15 { Value::Bytes(bytes[..].into()) } else { Value::String(decode(&bytes)) }
        }
        18 | 19 => timestamp(int64(reader)?, Some("NANOS")),
        20 => Value::string(crate::convert::uuid(&reader.bytes(16)?)),
        _ => return Err(Error::new(format!("parquet unsupported variant primitive type: {kind}"))),
    })
}
