//! Bind parameters: what may stand between a statement method's parentheses.
use crate::Value;
use rusqlite::ffi;
use rt_core::{Error, Result};
use std::ffi::{CStr, c_char, c_int};

/// One argument of `run`/`get`/`all`/`iterate`/`bind`.
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    /// The next positional (`?`) parameter.
    Value(Value),
    /// A JavaScript array: its elements are the next positional parameters.
    Array(Vec<Param>),
    /// A plain object: the named parameters (`:a`, `@a`, `$a`, `?1`), by name without the prefix. Extra names are ignored.
    Named(Vec<(String, Param)>),
    /// Something JavaScript lets you pass and better-sqlite3 refuses (a boolean): a `TypeError` when bound.
    Unbindable,
}

impl<T: Into<Value>> From<T> for Param {
    fn from(v: T) -> Self {
        Self::Value(v.into())
    }
}
/// As if the parsed JSON were passed: an array is positional, an object is named, a boolean is refused.
impl From<serde_json::Value> for Param {
    fn from(v: serde_json::Value) -> Self {
        use serde_json::Value as J;
        match v {
            J::Null => Self::Value(Value::Null),
            J::Bool(_) => Self::Unbindable,
            J::Number(n) => Self::Value(n.as_i64().map_or_else(|| Value::Real(n.as_f64().unwrap_or(f64::NAN)), Value::number)),
            J::String(s) => Self::Value(Value::Text(s)),
            J::Array(a) => Self::Array(a.into_iter().map(Into::into).collect()),
            J::Object(o) => o.into(),
        }
    }
}
impl From<&serde_json::Value> for Param {
    fn from(v: &serde_json::Value) -> Self {
        v.clone().into()
    }
}
impl From<serde_json::Map<String, serde_json::Value>> for Param {
    fn from(o: serde_json::Map<String, serde_json::Value>) -> Self {
        Self::Named(o.into_iter().map(|(k, v)| (k, v.into())).collect())
    }
}

/// The arguments of one call: `()`, one value, a tuple of up to 16, an array or `Vec` of one type, or [`params!`].
/// A lone `Vec<u8>` is many numbers: pass a blob as `(bytes,)`.
pub trait Params {
    fn into_params(self) -> Vec<Param>;
}

/// Arguments of mixed types, however many: `params![id, title, 5]`; or named ones: `params! { "id" => id }`.
#[macro_export]
macro_rules! params {
    ($($name:expr => $value:expr),+ $(,)?) => {
        $crate::Param::Named(vec![$(($name.to_string(), $crate::Param::from($value))),+])
    };
    ($($value:expr),* $(,)?) => {
        ::std::vec::Vec::<$crate::Param>::from([$($crate::Param::from($value)),*])
    };
}

impl Params for () {
    fn into_params(self) -> Vec<Param> {
        Vec::new()
    }
}
impl<T: Into<Param>> Params for Vec<T> {
    fn into_params(self) -> Vec<Param> {
        self.into_iter().map(Into::into).collect()
    }
}
impl<T: Into<Param>, const N: usize> Params for [T; N] {
    fn into_params(self) -> Vec<Param> {
        self.into_iter().map(Into::into).collect()
    }
}
impl<T: Clone + Into<Param>> Params for &[T] {
    fn into_params(self) -> Vec<Param> {
        self.iter().cloned().map(Into::into).collect()
    }
}
macro_rules! single {
    ($($t:ty),*) => {$(impl Params for $t {
        fn into_params(self) -> Vec<Param> {
            vec![self.into()]
        }
    })*};
}
single!(
    Param, Value, &Value, crate::BigInt, &str, String, &String, i32, i64, u32, u64, usize, f64, serde_json::Value,
    &serde_json::Value, serde_json::Map<String, serde_json::Value>
);
impl<T: Into<Value>> Params for Option<T> {
    fn into_params(self) -> Vec<Param> {
        vec![Param::Value(self.into())]
    }
}
macro_rules! tuples {
    ($(($($t:ident)+))*) => {$(
        impl<$($t: Into<Param>),+> Params for ($($t,)+) {
            #[allow(non_snake_case)]
            fn into_params(self) -> Vec<Param> {
                let ($($t,)+) = self;
                vec![$($t.into()),+]
            }
        }
    )*};
}
tuples!(
    (A) (A B) (A B C) (A B C D) (A B C D E) (A B C D E F) (A B C D E F G) (A B C D E F G H) (A B C D E F G H I)
    (A B C D E F G H I J) (A B C D E F G H I J K) (A B C D E F G H I J K L) (A B C D E F G H I J K L M)
    (A B C D E F G H I J K L M N) (A B C D E F G H I J K L M N O) (A B C D E F G H I J K L M N O P)
);

/// better-sqlite3's `Binder`: fills a statement's parameters, or says exactly what is wrong with them.
struct Binder {
    handle: *mut ffi::sqlite3_stmt,
    anon_index: c_int,
}

/// Binds `params`; on an error every binding is cleared.
///
/// # Safety
/// `handle` is a live prepared statement that is not being stepped.
pub(crate) unsafe fn bind(handle: *mut ffi::sqlite3_stmt, params: Vec<Param>) -> Result<()> {
    let mut binder = Binder { handle, anon_index: 0 };
    let bound = binder.bind(params);
    if bound.is_err() {
        // SAFETY: the caller's contract.
        unsafe { ffi::sqlite3_clear_bindings(handle) };
    }
    bound
}

impl Binder {
    fn bind(&mut self, params: Vec<Param>) -> Result<()> {
        // SAFETY (every ffi call in this impl): `bind`'s contract.
        let wanted = unsafe { ffi::sqlite3_bind_parameter_count(self.handle) };
        let mut count = 0;
        let mut bound_object = false;
        for param in params {
            match param {
                Param::Array(items) => {
                    count += items.len();
                    for item in items {
                        self.bind_next(item)?;
                    }
                }
                Param::Named(entries) => {
                    if bound_object {
                        return Err(Error::type_error("You cannot specify named parameters in two different objects"));
                    }
                    bound_object = true;
                    count += self.bind_named(wanted, entries)?;
                }
                value => {
                    self.bind_next(value)?;
                    count += 1;
                }
            }
        }
        let wanted_len = usize::try_from(wanted).unwrap_or(0);
        if count > wanted_len {
            return Err(Error::range_error("Too many parameter values were provided"));
        }
        if count < wanted_len {
            let has_names = (1..=wanted).any(|i| self.name(i).is_some());
            return Err(if !bound_object && has_names {
                Error::type_error("Missing named parameters")
            } else {
                Error::range_error("Too few parameter values were provided")
            });
        }
        Ok(())
    }

    /// The parameter's name without its prefix, or `None` for an anonymous (or absent) one.
    fn name(&self, index: c_int) -> Option<String> {
        let name = unsafe { ffi::sqlite3_bind_parameter_name(self.handle, index) };
        // The prefix (`:`, `@`, `$` or `?`) is always one byte.
        (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy().chars().skip(1).collect())
    }

    fn bind_named(&self, wanted: c_int, entries: Vec<(String, Param)>) -> Result<usize> {
        let mut count = 0;
        for index in 1..=wanted {
            let Some(name) = self.name(index) else { continue };
            // A repeated key: the last one is the property's value.
            let Some((_, param)) = entries.iter().rev().find(|(key, _)| *key == name) else {
                return Err(Error::range_error(format!("Missing named parameter \"{name}\"")));
            };
            self.bind_at(index, param.clone())?;
            count += 1;
        }
        Ok(count)
    }

    fn bind_next(&mut self, param: Param) -> Result<()> {
        loop {
            self.anon_index += 1;
            if unsafe { ffi::sqlite3_bind_parameter_name(self.handle, self.anon_index) }.is_null() {
                break;
            }
        }
        self.bind_at(self.anon_index, param)
    }

    fn bind_at(&self, index: c_int, param: Param) -> Result<()> {
        let Param::Value(value) = param else {
            return Err(Error::type_error("SQLite3 can only bind numbers, strings, bigints, buffers, and null"));
        };
        let status = unsafe {
            match &value {
                Value::Null => ffi::sqlite3_bind_null(self.handle, index),
                Value::Int(i) => ffi::sqlite3_bind_double(self.handle, index, *i as f64),
                Value::Real(r) => ffi::sqlite3_bind_double(self.handle, index, *r),
                Value::BigInt(i) => ffi::sqlite3_bind_int64(self.handle, index, *i),
                Value::Text(s) => {
                    let ptr = s.as_ptr().cast::<c_char>();
                    ffi::sqlite3_bind_text64(self.handle, index, ptr, s.len() as u64, ffi::SQLITE_TRANSIENT(), ffi::SQLITE_UTF8 as u8)
                }
                // An empty Vec's pointer is dangling but not null, so an empty blob stays a blob.
                Value::Blob(b) => ffi::sqlite3_bind_blob64(self.handle, index, b.as_ptr().cast(), b.len() as u64, ffi::SQLITE_TRANSIENT()),
            }
        };
        match status {
            ffi::SQLITE_OK => Ok(()),
            ffi::SQLITE_TOOBIG => Err(Error::range_error("The bound string, buffer, or bigint is too big")),
            ffi::SQLITE_RANGE => Err(Error::range_error("Too many parameter values were provided")),
            ffi::SQLITE_NOMEM => Err(Error::new("Out of memory")),
            _ => Err(Error::new("An unexpected error occured while trying to bind parameters")),
        }
    }
}
