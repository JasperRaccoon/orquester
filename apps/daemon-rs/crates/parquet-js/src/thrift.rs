//! Thrift's compact protocol (`thrift.js`).
use crate::reader::{MAX_DEPTH, Reader, array_length, bad_array, not_bytes, too_deep, undefined_read};
use bytes::Bytes;
use rt_core::{Error, Result};
use std::collections::BTreeMap;

/// A thrift element as hyparquet reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum Thrift {
    Bool(bool),
    Number(f64),
    BigInt(i128),
    Bytes(Bytes),
    List(Vec<Thrift>),
    Struct(Fields),
}
/// A thrift struct: field id to value.
pub type Fields = BTreeMap<i32, Thrift>;

pub(crate) fn deserialize(reader: &mut Reader) -> Result<Fields> {
    read_struct(reader, 0)
}

fn read_struct(reader: &mut Reader, depth: usize) -> Result<Fields> {
    if depth > MAX_DEPTH {
        return Err(too_deep());
    }
    let mut value = Fields::new();
    let mut fid = 0i32;
    while reader.offset < reader.length {
        let byte = reader.u8()?;
        let kind = byte & 0x0f;
        if kind == 0 {
            break;
        }
        let delta = i32::from(byte >> 4);
        fid = if delta != 0 { fid.wrapping_add(delta) } else { read_zigzag(reader)? };
        value.insert(fid, read_element(reader, kind, depth)?);
    }
    Ok(value)
}

fn read_element(reader: &mut Reader, kind: u8, depth: usize) -> Result<Thrift> {
    Ok(match kind {
        1 => Thrift::Bool(true),
        2 => Thrift::Bool(false),
        3 => Thrift::Number((reader.u8()? as i8).into()),
        4 | 5 => Thrift::Number(read_zigzag(reader)?.into()),
        6 => Thrift::BigInt(read_zigzag_big(reader)?),
        7 => Thrift::Number(f64::from_le_bytes(reader.read()?)),
        8 => {
            let length = read_var_int(reader)?;
            Thrift::Bytes(reader.bytes(length.into())?)
        }
        9 => {
            let byte = reader.u8()?;
            let element = byte & 0x0f;
            let mut size = i32::from(byte >> 4);
            if size == 15 {
                size = read_var_int(reader)?;
            }
            let size = array_length(size.into())?;
            let mut values = Vec::with_capacity(size.min(1 << 16));
            for _ in 0..size {
                // Past the end every struct reads as `{}`: a corrupt size, not a real list.
                if reader.offset >= reader.length && size > 1 << 20 {
                    return Err(bad_array());
                }
                values.push(match element {
                    1 | 2 => Thrift::Bool(reader.u8()? == 1),
                    _ => read_element(reader, element, depth)?,
                });
            }
            Thrift::List(values)
        }
        12 => Thrift::Struct(read_struct(reader, depth + 1)?),
        _ => return Err(Error::new(format!("thrift unhandled type: {kind}"))),
    })
}

/// Unsigned LEB128, as the int32 JS makes of it.
pub(crate) fn read_var_int(reader: &mut Reader) -> Result<i32> {
    let (mut result, mut shift) = (0i32, 0u32);
    loop {
        let byte = reader.u8()?;
        result |= i32::from(byte & 0x7f).wrapping_shl(shift);
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift = shift.wrapping_add(7);
    }
}
fn read_zigzag(reader: &mut Reader) -> Result<i32> {
    let zigzag = read_var_int(reader)?;
    Ok((zigzag as u32 >> 1) as i32 ^ -(zigzag & 1))
}
pub(crate) fn read_zigzag_big(reader: &mut Reader) -> Result<i128> {
    let (mut result, mut shift) = (0u128, 0u32);
    loop {
        let byte = reader.u8()?;
        result |= u128::from(byte & 0x7f).checked_shl(shift).unwrap_or(0);
        if byte & 0x80 == 0 {
            return Ok((result >> 1) as i128 ^ -((result & 1) as i128));
        }
        shift = shift.saturating_add(7);
    }
}

/// `metadata.field_n` and what hyparquet makes of it.
pub(crate) trait FieldsExt {
    fn number(&self, id: i32) -> Option<f64>;
    fn int(&self, id: i32) -> Option<i64>;
    fn bool(&self, id: i32) -> Option<bool>;
    fn bytes(&self, id: i32) -> Option<&Bytes>;
    fn string(&self, id: i32) -> Result<Option<String>>;
    fn fields(&self, id: i32) -> Option<&Fields>;
    /// `field_n?.map(…)`.
    fn list(&self, id: i32, what: &str) -> Result<Option<&[Thrift]>>;
    /// `field_n.map(…)`.
    fn required_list(&self, id: i32, what: &str) -> Result<&[Thrift]>;
    fn ints(&self, id: i32) -> Option<Vec<i64>>;
    /// `names[field_n]`.
    fn name(&self, id: i32, names: &[&'static str]) -> Option<&'static str>;
}
impl FieldsExt for Fields {
    fn number(&self, id: i32) -> Option<f64> {
        match self.get(&id)? {
            Thrift::Number(n) => Some(*n),
            Thrift::BigInt(n) => Some(*n as f64),
            _ => None,
        }
    }
    fn int(&self, id: i32) -> Option<i64> {
        self.get(&id)?.int()
    }
    fn bool(&self, id: i32) -> Option<bool> {
        if let Thrift::Bool(b) = self.get(&id)? { Some(*b) } else { None }
    }
    fn bytes(&self, id: i32) -> Option<&Bytes> {
        if let Thrift::Bytes(b) = self.get(&id)? { Some(b) } else { None }
    }
    fn string(&self, id: i32) -> Result<Option<String>> {
        self.get(&id).map(Thrift::text).transpose()
    }
    fn fields(&self, id: i32) -> Option<&Fields> {
        if let Thrift::Struct(f) = self.get(&id)? { Some(f) } else { None }
    }
    fn list(&self, id: i32, what: &str) -> Result<Option<&[Thrift]>> {
        match self.get(&id) {
            None => Ok(None),
            Some(Thrift::List(l)) => Ok(Some(l)),
            // Bytes have a `map` too.
            Some(Thrift::Bytes(b)) if b.is_empty() => Ok(Some(&[])),
            Some(_) => Err(Error::type_error(format!("{what}.map is not a function"))),
        }
    }
    fn required_list(&self, id: i32, what: &str) -> Result<&[Thrift]> {
        self.list(id, what)?.ok_or_else(|| undefined_read("map"))
    }
    fn ints(&self, id: i32) -> Option<Vec<i64>> {
        if let Thrift::List(l) = self.get(&id)? { Some(l.iter().filter_map(Thrift::int).collect()) } else { None }
    }
    fn name(&self, id: i32, names: &[&'static str]) -> Option<&'static str> {
        names.get(usize::try_from(self.int(id)?).ok()?).copied()
    }
}
impl Thrift {
    pub(crate) fn int(&self) -> Option<i64> {
        match self {
            Thrift::Number(n) if n.fract() == 0.0 => Some(*n as i64),
            Thrift::BigInt(n) => i64::try_from(*n).ok(),
            _ => None,
        }
    }
    pub(crate) fn text(&self) -> Result<String> {
        if let Thrift::Bytes(b) = self { Ok(crate::reader::decode(b).to_string()) } else { Err(not_bytes()) }
    }
    /// The element's fields: none when it is not a struct, as every `element.field_n` is then undefined.
    pub(crate) fn as_fields(&self) -> &Fields {
        static NONE: Fields = Fields::new();
        if let Thrift::Struct(f) = self { f } else { &NONE }
    }
}
