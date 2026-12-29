//! The JavaScript/Node execution semantics the port is written against. See PORTING.md.
pub mod abort;
pub mod assets;
pub mod env;
pub mod error;
pub mod events;
pub mod inspect;
pub mod npm;
pub mod promise;
pub mod runtime;
pub mod tick;
pub mod string_enum;
pub mod time;

pub use env::Env;
pub use error::{Error, ErrorClass, Result};
pub use futures::future::LocalBoxFuture;
pub use promise::{Deferred, Promise, spawn};
pub use runtime::blocking;
pub use tick::next_tick;

/// As a C API reads a JavaScript string: up to its first NUL.
pub fn c_string(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s.split('\0').next().unwrap_or_default()).unwrap_or_default()
}
