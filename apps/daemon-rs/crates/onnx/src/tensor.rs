//! `ort.Tensor`.
use rt_core::{Error, Result};
use std::sync::Arc;

/// A tensor's elements, as the typed array JavaScript keeps them in. Clones share the elements.
#[derive(Clone, Debug, PartialEq)]
pub enum TensorData {
    Float32(Arc<Vec<f32>>),
    Float64(Arc<Vec<f64>>),
    Int8(Arc<Vec<i8>>),
    /// `uint8`, and `bool` as 0 and 1.
    Uint8(Arc<Vec<u8>>),
    Int16(Arc<Vec<i16>>),
    /// `uint16`, and the bits of `float16`.
    Uint16(Arc<Vec<u16>>),
    Int32(Arc<Vec<i32>>),
    Uint32(Arc<Vec<u32>>),
    Int64(Arc<Vec<i64>>),
    Uint64(Arc<Vec<u64>>),
    String(Arc<Vec<String>>),
}

macro_rules! tensor_data {
    ($($variant:ident $ty:ty, $as:ident;)*) => {
        $(impl From<Vec<$ty>> for TensorData {
            fn from(data: Vec<$ty>) -> Self { Self::$variant(Arc::new(data)) }
        })*
        impl TensorData {
            /// The number of elements.
            pub fn len(&self) -> usize {
                match self { $(Self::$variant(v) => v.len(),)* }
            }
            $(#[doc = concat!("The elements when this is a list of `", stringify!($ty), "`.")]
            pub fn $as(&self) -> Option<&[$ty]> {
                match self { Self::$variant(v) => Some(v), _ => None }
            })*
        }
    };
}
tensor_data! {
    Float32 f32, as_f32;
    Float64 f64, as_f64;
    Int8 i8, as_i8;
    Uint8 u8, as_u8;
    Int16 i16, as_i16;
    Uint16 u16, as_u16;
    Int32 i32, as_i32;
    Uint32 u32, as_u32;
    Int64 i64, as_i64;
    Uint64 u64, as_u64;
    String String, as_strings;
}
impl From<Vec<bool>> for TensorData {
    fn from(data: Vec<bool>) -> Self {
        data.into_iter().map(u8::from).collect::<Vec<_>>().into()
    }
}
impl TensorData {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The raw elements, for the C API; strings have none.
    pub(crate) fn bytes(&self) -> Option<(*const u8, usize)> {
        fn raw<T>(v: &[T]) -> Option<(*const u8, usize)> {
            Some((v.as_ptr().cast(), size_of_val(v)))
        }
        match self {
            Self::Float32(v) => raw(v),
            Self::Float64(v) => raw(v),
            Self::Int8(v) => raw(v),
            Self::Uint8(v) => raw(v),
            Self::Int16(v) => raw(v),
            Self::Uint16(v) => raw(v),
            Self::Int32(v) => raw(v),
            Self::Uint32(v) => raw(v),
            Self::Int64(v) => raw(v),
            Self::Uint64(v) => raw(v),
            Self::String(_) => None,
        }
    }
}

/// The element types the Node binding takes, with their `ONNXTensorElementDataType` and the array
/// class each needs.
const TYPES: [(&str, i32, &str); 13] = [
    ("float32", 1, "Float32Array"),
    ("uint8", 2, "Uint8Array"),
    ("int8", 3, "Int8Array"),
    ("uint16", 4, "Uint16Array"),
    ("int16", 5, "Int16Array"),
    ("int32", 6, "Int32Array"),
    ("int64", 7, "BigInt64Array"),
    ("string", 8, ""),
    ("bool", 9, "Uint8Array"),
    ("float16", 10, "Float16Array"),
    ("float64", 11, "Float64Array"),
    ("uint32", 12, "Uint32Array"),
    ("uint64", 13, "BigUint64Array"),
];
pub(crate) fn type_id(name: &str) -> Option<i32> {
    TYPES.iter().find(|t| t.0 == name).map(|t| t.1)
}
/// A tensor type's JS name; 21 and 22 appear only in a model's metadata.
pub(crate) fn type_name(id: i32) -> Option<&'static str> {
    match id {
        21 => Some("uint4"),
        22 => Some("int4"),
        _ => TYPES.iter().find(|t| t.1 == id).map(|t| t.0),
    }
}

/// `ort.Tensor`: typed elements with their dimensions. Clones share the elements.
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    /// `type`: `"float32"`, `"int64"`, `"string"`…
    pub kind: &'static str,
    pub data: TensorData,
    pub dims: Vec<i64>,
}
impl Tensor {
    /// `new Tensor(type, data, dims)`. Throws the package's errors: an unknown type, elements of
    /// another type, a negative dimension, or a count that does not match the dimensions.
    pub fn new(kind: &str, data: impl Into<TensorData>, dims: &[i64]) -> Result<Self> {
        let data = data.into();
        let Some(&(kind, _, array)) = TYPES.iter().find(|t| t.0 == kind) else {
            return Err(Error::type_error(format!("Unsupported tensor type: {kind}.")));
        };
        let right = match &data {
            TensorData::Float32(_) => kind == "float32",
            TensorData::Float64(_) => kind == "float64",
            TensorData::Int8(_) => kind == "int8",
            TensorData::Uint8(_) => matches!(kind, "uint8" | "bool"),
            TensorData::Int16(_) => kind == "int16",
            TensorData::Uint16(_) => matches!(kind, "uint16" | "float16"),
            TensorData::Int32(_) => kind == "int32",
            TensorData::Uint32(_) => kind == "uint32",
            TensorData::Int64(_) => kind == "int64",
            TensorData::Uint64(_) => kind == "uint64",
            TensorData::String(_) => kind == "string",
        };
        if !right {
            return Err(Error::type_error(match kind {
                "string" => "A string tensor's data must be a string array.".into(),
                _ => format!("A {kind} tensor's data must be type of function {array}() {{ [native code] }}"),
            }));
        }
        let mut size = 1f64;
        for (i, &d) in dims.iter().enumerate() {
            if d < 0 {
                return Err(Error::range_error(format!("dims[{i}] must be a non-negative integer, got: {d}")));
            }
            size *= d as f64;
        }
        if size != data.len() as f64 {
            return Err(Error::new(format!("Tensor's size({size}) does not match data length({}).", data.len())));
        }
        Ok(Self { kind, data, dims: dims.to_vec() })
    }
    /// The number of elements.
    pub fn size(&self) -> usize {
        self.data.len()
    }
}
