//! `DecodedArray`: a page's values, packed while they are plain numbers.
use crate::value::Value;
use bytes::Bytes;

pub(crate) enum Decoded {
    Values(Vec<Value>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    I64(Vec<i64>),
    U64(Vec<u64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Bytes(Vec<Bytes>),
}
impl Decoded {
    pub fn len(&self) -> usize {
        match self {
            Decoded::Values(v) => v.len(),
            Decoded::I32(v) => v.len(),
            Decoded::U32(v) => v.len(),
            Decoded::I64(v) => v.len(),
            Decoded::U64(v) => v.len(),
            Decoded::F32(v) => v.len(),
            Decoded::F64(v) => v.len(),
            Decoded::Bytes(v) => v.len(),
        }
    }
    /// `Undefined` past the end.
    pub fn get(&self, i: usize) -> Value {
        match self {
            Decoded::Values(v) => v.get(i).cloned(),
            Decoded::I32(v) => v.get(i).map(|n| Value::Number((*n).into())),
            Decoded::U32(v) => v.get(i).map(|n| Value::Number((*n).into())),
            Decoded::I64(v) => v.get(i).map(|n| Value::BigInt((*n).into())),
            Decoded::U64(v) => v.get(i).map(|n| Value::BigInt((*n).into())),
            Decoded::F32(v) => v.get(i).map(|n| Value::Number((*n).into())),
            Decoded::F64(v) => v.get(i).map(|n| Value::Number(*n)),
            Decoded::Bytes(v) => v.get(i).map(|b| Value::Bytes(b[..].into())),
        }
        .unwrap_or_default()
    }
    pub fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        (0..self.len()).map(|i| self.get(i))
    }
    pub fn into_values(self) -> Vec<Value> {
        if let Decoded::Values(v) = self { v } else { self.iter().collect() }
    }
}
