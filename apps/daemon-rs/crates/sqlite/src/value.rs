//! A value as JavaScript sees it.
use serde_json::json;

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE: u64 = 1 << 53;

/// A JavaScript `bigint` (`5n`): binds as an INTEGER, where a plain number binds as a REAL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BigInt(pub i64);

/// One SQLite value. `Int` and `Real` are both JavaScript numbers, so `Int(3) == Real(3.0)`.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Null,
    /// An INTEGER within ±2^53 (a larger one reads as `Real`, rounded, as in JavaScript). Binds as a REAL.
    Int(i64),
    /// A REAL.
    Real(f64),
    /// What an INTEGER reads as when safe integers are on; binds as an INTEGER.
    BigInt(i64),
    Text(String),
    /// A `Buffer`.
    Blob(Vec<u8>),
}

impl Value {
    /// The JavaScript number an SQLite INTEGER reads as.
    pub(crate) fn number(i: i64) -> Self {
        if i.unsigned_abs() <= MAX_SAFE { Self::Int(i) } else { Self::Real(i as f64) }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
    /// The string, or `None` for any other type (`typeof v === "string"`).
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s),
            _ => None,
        }
    }
    /// The integer, or `None` for another type or a fraction (`Number.isInteger(v)`).
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) | Self::BigInt(i) => Some(*i),
            Self::Real(r) if r.fract() == 0.0 && (-(2f64.powi(63))..2f64.powi(63)).contains(r) => Some(*r as i64),
            _ => None,
        }
    }
    /// The number, or `None` for another type (`typeof v === "number"`).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) | Self::BigInt(i) => Some(*i as f64),
            Self::Real(r) => Some(*r),
            _ => None,
        }
    }
    /// The bytes, or `None` for another type (`Buffer.isBuffer(v)`).
    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b),
            _ => None,
        }
    }
    /// What `JSON.stringify` writes: a whole REAL is an integer, ±Infinity is null, a blob is `{type:"Buffer",data:[…]}`.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Int(i) | Self::BigInt(i) => json!(i),
            Self::Real(r) if r.fract() == 0.0 && r.abs() <= MAX_SAFE as f64 => json!(*r as i64),
            Self::Real(r) => json!(r),
            Self::Text(s) => json!(s),
            Self::Blob(b) => json!({ "type": "Buffer", "data": b }),
        }
    }
    pub(crate) fn into_json(self) -> serde_json::Value {
        match self {
            Self::Text(s) => serde_json::Value::String(s),
            other => other.to_json(),
        }
    }
}

/// `===`, with blobs compared by content.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::BigInt(a), Self::BigInt(b)) => a == b,
            (Self::BigInt(_), _) | (_, Self::BigInt(_)) => false,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Blob(a), Self::Blob(b)) => a == b,
            _ => matches!((self.as_f64(), other.as_f64()), (Some(a), Some(b)) if a == b),
        }
    }
}

impl From<BigInt> for Value {
    fn from(v: BigInt) -> Self {
        Self::BigInt(v.0)
    }
}
macro_rules! ints {
    ($($t:ty)*) => {$(impl From<$t> for Value {
        fn from(v: $t) -> Self {
            i64::try_from(v).map_or(Self::Real(v as f64), Self::number)
        }
    })*};
}
ints!(i8 i16 i32 i64 isize u8 u16 u32 u64 usize);
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Self::Real(v)
    }
}
impl From<f32> for Value {
    fn from(v: f32) -> Self {
        Self::Real(v.into())
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Text(v.to_owned())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<std::borrow::Cow<'_, str>> for Value {
    fn from(v: std::borrow::Cow<'_, str>) -> Self {
        Self::Text(v.into_owned())
    }
}
impl From<Vec<u8>> for Value {
    fn from(v: Vec<u8>) -> Self {
        Self::Blob(v)
    }
}
impl From<&[u8]> for Value {
    fn from(v: &[u8]) -> Self {
        Self::Blob(v.to_owned())
    }
}
/// `null` and `undefined` both bind as NULL.
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}
impl<T: Clone + Into<Value>> From<&T> for Value {
    fn from(v: &T) -> Self {
        v.clone().into()
    }
}
