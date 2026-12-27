//! `Val`: a JS value that may be `undefined`.
use rt::json::{self, Value};
use std::ops::Deref;

/// What refinements and transforms get and return: a JSON value, or `undefined` (`Val(None)`).
///
/// Derefs to the `Value` (`undefined` reads as `Null`), so `v.as_str()`, `v["key"]`, `v.as_object()` work directly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Val(pub Option<Value>);

/// `undefined`: `.catch(UNDEFINED)`.
pub const UNDEFINED: Val = Val(None);
static NULL: Value = Value::Null;

impl Val {
    /// `v === undefined`.
    pub fn is_undefined(&self) -> bool {
        self.0.is_none()
    }
    /// `v === null`: false for `undefined`.
    pub fn is_null(&self) -> bool {
        self.0 == Some(Value::Null)
    }
    /// `v == null`: `null` or `undefined`.
    pub fn is_nullish(&self) -> bool {
        self.0.as_ref().is_none_or(Value::is_null)
    }
    /// `v ?? undefined`: `null` becomes `undefined`.
    pub fn non_null(self) -> Val {
        Val(self.0.filter(|v| !v.is_null()))
    }
    /// The string it is (after `z.string()` it always is one); `""` for anything else.
    pub fn str(&self) -> &str {
        self.as_str().unwrap_or("")
    }
    /// The number it is; `NaN` for anything else.
    pub fn num(&self) -> f64 {
        self.as_f64().unwrap_or(f64::NAN)
    }
    /// The `Value`, `undefined` as `Null`.
    pub fn into_value(self) -> Value {
        self.0.unwrap_or(Value::Null)
    }
    /// `None` when `undefined`.
    pub fn as_ref(&self) -> Option<&Value> {
        self.0.as_ref()
    }
}
impl Deref for Val {
    type Target = Value;
    fn deref(&self) -> &Value {
        self.0.as_ref().unwrap_or(&NULL)
    }
}

/// `z.NEVER`: what a transform returns after `ctx.add_issue`. `NEVER.into()` where the closure returns a `Val`.
#[derive(Clone, Copy, Debug)]
pub struct Never;
pub const NEVER: Never = Never;
impl From<Never> for Val {
    /// zod's frozen `INVALID` object: a later refinement does see it.
    fn from(_: Never) -> Self {
        Val(Some(serde_json::json!({ "status": "aborted" })))
    }
}
impl From<Value> for Val {
    fn from(v: Value) -> Self {
        Val(Some(v))
    }
}
impl From<&Value> for Val {
    fn from(v: &Value) -> Self {
        Val(Some(v.clone()))
    }
}
impl From<f64> for Val {
    fn from(n: f64) -> Self {
        Val(Some(json::number(n)))
    }
}
macro_rules! from {
    ($($t:ty)*) => {$(
        impl From<$t> for Val {
            fn from(v: $t) -> Self { Val(Some(v.into())) }
        }
        impl From<Option<$t>> for Val {
            fn from(v: Option<$t>) -> Self { Val(v.map(Into::into)) }
        }
    )*};
}
from! { &str String bool i32 u32 i64 u64 usize Vec<Value> json::Map<String, Value> }
impl From<Option<Value>> for Val {
    fn from(v: Option<Value>) -> Self {
        Val(v)
    }
}

/// What `parse` and `safe_parse` take: `&Value`, `&Val`, or an `Option<&Value>` whose `None` is `undefined`.
pub struct Input<'a>(pub(crate) Option<&'a Value>);
impl<'a> From<&'a Value> for Input<'a> {
    fn from(v: &'a Value) -> Self {
        Input(Some(v))
    }
}
impl<'a> From<Option<&'a Value>> for Input<'a> {
    fn from(v: Option<&'a Value>) -> Self {
        Input(v)
    }
}
impl<'a> From<&'a Option<Value>> for Input<'a> {
    fn from(v: &'a Option<Value>) -> Self {
        Input(v.as_ref())
    }
}
impl<'a> From<&'a Val> for Input<'a> {
    fn from(v: &'a Val) -> Self {
        Input(v.0.as_ref())
    }
}

/// A number written as any Rust integer or float: `.min(1)`, `.max(MAX_CHARS)`, `.min(0.5)`.
pub trait Num: Copy {
    fn f64(self) -> f64;
}
macro_rules! nums { ($($t:ty)*) => {$( impl Num for $t { fn f64(self) -> f64 { self as f64 } } )*}; }
nums! { i8 i16 i32 i64 isize u8 u16 u32 u64 usize f32 f64 }
