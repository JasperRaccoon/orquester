//! From stored types to JavaScript's (`convert.js`, `wkb.js`).
use crate::decoded::Decoded;
use crate::metadata::SchemaElement;
use crate::reader::{MAX_DEPTH, Reader, decode, mixed_bigint, not_bytes, too_deep};
use crate::schema::SchemaTree;
use crate::value::{Object, Value};
use bytes::Bytes;
use rt_core::{Error, Result};

/// `10 ** exponent`, with V8's two inexact powers.
pub(crate) fn pow10(exponent: i64) -> f64 {
    match exponent {
        23 => 1.0000000000000001e23,
        210 => 1.0000000000000001e210,
        _ => format!("1e{exponent}").parse().unwrap_or(f64::NAN),
    }
}
pub(crate) fn date_from_days(days: f64) -> Value {
    Value::date(days * 86_400_000.0)
}
/// `timestampFromMilliseconds`, `…Microseconds`, `…Nanoseconds`.
pub(crate) fn timestamp(value: i128, unit: Option<&str>) -> Value {
    let ms = match unit {
        Some("MICROS") => value / 1000,
        Some("NANOS") => value / 1_000_000,
        _ => value,
    };
    Value::date(ms as f64)
}
/// A signed big-endian integer.
pub(crate) fn parse_decimal(bytes: &[u8]) -> f64 {
    let Some(first) = bytes.first() else { return 0.0 };
    let negative = first & 0x80 != 0;
    let digits = &bytes[bytes.iter().take_while(|b| **b == if negative { 0xff } else { 0 }).count()..];
    if digits.len() < 16 {
        let start: i128 = if negative { -1 } else { 0 };
        return digits.iter().fold(start, |n, b| n << 8 | i128::from(*b)) as f64;
    }
    // Wider than any decimal parquet defines: the magnitude's leading bits, rounded once.
    let mut magnitude = digits.to_vec();
    if negative {
        for byte in &mut magnitude {
            *byte = !*byte;
        }
        for byte in magnitude.iter_mut().rev() {
            let (sum, carry) = byte.overflowing_add(1);
            *byte = sum;
            if !carry {
                break;
            }
        }
        if magnitude.iter().all(|b| *b == 0) {
            magnitude.insert(0, 1);
        }
    }
    let zeros = magnitude.iter().take_while(|b| **b == 0).count();
    let (head, tail) = magnitude[zeros..].split_at((magnitude.len() - zeros).min(15));
    let sticky = u128::from(tail.iter().any(|b| *b != 0));
    let head = head.iter().fold(0u128, |n, b| n << 8 | u128::from(*b)) << 1 | sticky;
    let value = head as f64 * 2f64.powi(tail.len() as i32 * 8 - 1);
    if negative { -value } else { value }
}
pub(crate) fn parse_float16(bytes: &[u8]) -> f64 {
    let byte = |i| bytes.get(i).copied().map_or(0, i32::from);
    let bits = byte(1) << 8 | byte(0);
    let sign = if bits >> 15 != 0 { -1.0 } else { 1.0 };
    let (exponent, fraction) = (bits >> 10 & 0x1f, f64::from(bits & 0x3ff));
    match exponent {
        0 => sign * 2f64.powi(-14) * (fraction / 1024.0),
        0x1f if fraction != 0.0 => f64::NAN,
        0x1f => sign * f64::INFINITY,
        _ => sign * 2f64.powi(exponent - 15) * (1.0 + fraction / 1024.0),
    }
}
pub(crate) fn uuid(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let part = |from: usize, to: usize| hex.get(from.min(hex.len())..to.min(hex.len())).unwrap_or_default();
    format!("{}-{}-{}-{}-{}", part(0, 8), part(8, 12), part(12, 16), part(16, 20), part(20, 32))
}

/// What converting a column needs to know about it.
pub(crate) struct Column<'a> {
    pub element: &'a SchemaElement,
    pub schema_path: &'a [&'a SchemaTree],
    /// Bytes of no declared kind are text, unless this says no.
    pub utf8: bool,
}

/// Dereferences the dictionary, whose values are converted already, or converts the page's own values.
pub(crate) fn convert_with_dictionary(data: Decoded, dictionary: Option<&Decoded>, encoding: Option<&str>, column: &Column) -> Result<Decoded> {
    let Some(dictionary) = dictionary.filter(|_| encoding.is_some_and(|e| e.ends_with("_DICTIONARY"))) else {
        return convert(data, column);
    };
    let indices = match data {
        Decoded::I32(v) => v,
        // Not indices: a corrupt page.
        _ => return Ok(Decoded::Values(vec![Value::Undefined; data.len()])),
    };
    // Packed as the dictionary is, while every index is in it.
    macro_rules! packed {
        ($values:expr, $kind:ident) => {{
            let all: Option<Vec<_>> = indices.iter().map(|i| $values.get(usize::try_from(*i).ok()?).cloned()).collect();
            if let Some(all) = all {
                return Ok(Decoded::$kind(all));
            }
        }};
    }
    match dictionary {
        Decoded::Values(v) => packed!(v, Values),
        Decoded::I32(v) => packed!(v, I32),
        Decoded::U32(v) => packed!(v, U32),
        Decoded::I64(v) => packed!(v, I64),
        Decoded::U64(v) => packed!(v, U64),
        Decoded::F32(v) => packed!(v, F32),
        Decoded::F64(v) => packed!(v, F64),
        // Shared rather than copied for every row.
        Decoded::Bytes(_) => {
            let shared: Vec<Value> = dictionary.iter().collect();
            return Ok(Decoded::Values(indices.iter().map(|i| shared.get(*i as usize).cloned().unwrap_or_default()).collect()));
        }
    }
    Ok(Decoded::Values(indices.iter().map(|i| usize::try_from(*i).map_or(Value::Undefined, |i| dictionary.get(i))).collect()))
}

fn number(value: Value) -> Result<f64> {
    match value {
        Value::Number(n) => Ok(n),
        Value::Bool(b) => Ok(f64::from(b)),
        Value::BigInt(_) => Err(mixed_bigint()),
        _ => Ok(f64::NAN),
    }
}
/// A timestamp of any stored type; only milliseconds may be a plain number.
fn timestamp_of(value: &Value, unit: Option<&str>) -> Result<Value> {
    match value {
        Value::BigInt(n) => Ok(timestamp(*n, unit)),
        _ if matches!(unit, Some("MICROS" | "NANOS")) => Err(mixed_bigint()),
        Value::Number(n) => Ok(Value::date(*n)),
        _ => Ok(Value::Date(f64::NAN)),
    }
}
/// Applies a parser of bytes; what is not bytes is what an unresolved dictionary index gives.
fn map_bytes(data: Decoded, parse: impl Fn(&Bytes) -> Result<Value>) -> Result<Decoded> {
    if let Decoded::Bytes(items) = &data {
        return Ok(Decoded::Values(items.iter().map(parse).collect::<Result<_>>()?));
    }
    let one = |v: Value| if v.is_truthy() { Err(not_bytes()) } else { Ok(v) };
    Ok(Decoded::Values(data.iter().map(one).collect::<Result<_>>()?))
}

pub(crate) fn convert(data: Decoded, column: &Column) -> Result<Decoded> {
    let element = column.element;
    let logical = element.logical_type.as_ref();
    let (physical, converted, logical_type) = (element.r#type, element.converted_type, logical.map(|l| l.r#type));
    let integer = |width: i64| logical_type == Some("INTEGER") && logical.is_some_and(|l| l.bit_width == Some(width) && !l.is_signed.unwrap_or(false));
    let map = |data: Decoded, f: &dyn Fn(Value) -> Result<Value>| Ok(Decoded::Values(data.iter().map(f).collect::<Result<_>>()?));

    let in_variant = column.schema_path.iter().any(|s| s.element.logical_type.as_ref().is_some_and(|l| l.r#type == "VARIANT"));
    if in_variant && physical == Some("BYTE_ARRAY") && converted != Some("UTF8") && logical_type != Some("STRING") {
        return Ok(data);
    }
    match converted {
        Some("DECIMAL") => {
            let factor = pow10(-element.scale.unwrap_or(0));
            return Ok(Decoded::F64(match &data {
                Decoded::Bytes(items) => items.iter().map(|b| parse_decimal(b) * factor).collect(),
                _ => data.iter().map(|v| v.as_f64().unwrap_or(f64::NAN) * factor).collect(),
            }));
        }
        None if physical == Some("INT96") => {
            return map(data, &|v| {
                let Value::BigInt(v) = v else { return Err(mixed_bigint()) };
                let days = (v >> 64) - 2_440_588;
                Ok(timestamp(days * 86_400_000_000_000 + (v & 0xffff_ffff_ffff_ffff), Some("NANOS")))
            });
        }
        Some("DATE") => return map(data, &|v| number(v).map(date_from_days)),
        Some("TIMESTAMP_MILLIS") => return map(data, &|v| timestamp_of(&v, None)),
        Some("TIMESTAMP_MICROS") => return map(data, &|v| timestamp_of(&v, Some("MICROS"))),
        Some("JSON") => return map_bytes(data, |b| rt_js::json::parse(&decode(b)).map(Value::from)),
        Some("BSON") => return Err(Error::new("parquet bson not supported")),
        Some("INTERVAL") => return Err(Error::new("parquet interval not supported")),
        _ => {}
    }
    if let Some("GEOMETRY" | "GEOGRAPHY") = logical_type {
        return map_bytes(data, |b| wkb_to_geojson(&mut Reader::new(b.clone()), 0));
    }
    if logical_type == Some("UUID") {
        return map_bytes(data, |b| Ok(Value::string(uuid(b))));
    }
    if converted == Some("UTF8") || logical_type == Some("STRING") || column.utf8 && physical == Some("BYTE_ARRAY") {
        return map_bytes(data, |b| Ok(Value::String(decode(b))));
    }
    if converted == Some("UINT_64") || integer(64) {
        return Ok(if let Decoded::I64(v) = data { Decoded::U64(v.into_iter().map(|n| n as u64).collect()) } else { data });
    }
    if converted == Some("UINT_32") || integer(32) {
        return Ok(if let Decoded::I32(v) = data { Decoded::U32(v.into_iter().map(|n| n as u32).collect()) } else { data });
    }
    if logical_type == Some("FLOAT16") {
        return Ok(match &data {
            Decoded::Bytes(items) => Decoded::F64(items.iter().map(|b| parse_float16(b)).collect()),
            _ => Decoded::Values(vec![Value::Undefined; data.len()]),
        });
    }
    if logical_type == Some("TIMESTAMP") {
        let unit = logical.and_then(|l| l.unit);
        return map(data, &|v| timestamp_of(&v, unit));
    }
    Ok(data)
}

struct WkbFlags {
    little_endian: bool,
    kind: u32,
    dimensions: u32,
    count: u32,
}
fn wkb_u32(reader: &mut Reader, little_endian: bool) -> Result<u32> {
    reader.read().map(if little_endian { u32::from_le_bytes } else { u32::from_be_bytes })
}
fn wkb_flags(reader: &mut Reader) -> Result<WkbFlags> {
    let little_endian = reader.u8()? == 1;
    let raw = wkb_u32(reader, little_endian)?;
    let (kind, flags) = (raw % 1000, raw / 1000);
    let count = if kind > 1 && kind <= 7 { wkb_u32(reader, little_endian)? } else { 0 };
    // XY, XYZ, XYM, XYZM.
    let dimensions = 2 + u32::from(flags != 0) + u32::from(flags == 3);
    Ok(WkbFlags { little_endian, kind, dimensions, count })
}
fn wkb_position(reader: &mut Reader, flags: &WkbFlags) -> Result<Value> {
    let from = if flags.little_endian { f64::from_le_bytes } else { f64::from_be_bytes };
    Ok(Value::array((0..flags.dimensions).map(|_| reader.read().map(|b| Value::Number(from(b)))).collect::<Result<_>>()?))
}
fn wkb_line(reader: &mut Reader, flags: &WkbFlags, count: u32) -> Result<Value> {
    Ok(Value::array((0..count).map(|_| wkb_position(reader, flags)).collect::<Result<_>>()?))
}
fn wkb_polygon(reader: &mut Reader, flags: &WkbFlags) -> Result<Value> {
    let ring = |_| {
        let count = wkb_u32(reader, flags.little_endian)?;
        wkb_line(reader, flags, count)
    };
    Ok(Value::array((0..flags.count).map(ring).collect::<Result<_>>()?))
}
/// `wkbToGeojson`.
fn wkb_to_geojson(reader: &mut Reader, depth: usize) -> Result<Value> {
    if depth > MAX_DEPTH {
        return Err(too_deep());
    }
    let flags = wkb_flags(reader)?;
    let count = 0..flags.count;
    let (name, coordinates) = match flags.kind {
        1 => ("Point", wkb_position(reader, &flags)?),
        2 => ("LineString", wkb_line(reader, &flags, flags.count)?),
        3 => ("Polygon", wkb_polygon(reader, &flags)?),
        4 => ("MultiPoint", Value::array(count.map(|_| wkb_flags(reader).and_then(|f| wkb_position(reader, &f))).collect::<Result<_>>()?)),
        5 => ("MultiLineString", Value::array(count.map(|_| wkb_flags(reader).and_then(|f| wkb_line(reader, &f, f.count))).collect::<Result<_>>()?)),
        6 => ("MultiPolygon", Value::array(count.map(|_| wkb_flags(reader).and_then(|f| wkb_polygon(reader, &f))).collect::<Result<_>>()?)),
        7 => {
            let geometries = Value::array(count.map(|_| wkb_to_geojson(reader, depth + 1)).collect::<Result<_>>()?);
            return Ok(Value::object(Object::from_entries(vec![("type", Value::string("GeometryCollection")), ("geometries", geometries)])));
        }
        kind => return Err(Error::new(format!("Unsupported geometry type: {kind}"))),
    };
    Ok(Value::object(Object::from_entries(vec![("type", Value::string(name)), ("coordinates", coordinates)])))
}
