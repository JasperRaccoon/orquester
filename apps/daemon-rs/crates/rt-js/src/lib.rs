//! JavaScript language and library semantics: strings, numbers, JSON, RegExp, Date, Intl, URL, Buffer, crypto.
//!
//! One rule applies everywhere: a Rust `String` cannot hold a lone UTF-16 surrogate. Where JavaScript would
//! produce one (cutting an emoji in half, parsing `"\ud800"`), the result holds U+FFFD in its place, which is
//! also one unit long and is what JavaScript itself writes to a file or a socket.
pub mod base64;
pub mod bcrypt;
pub mod buffer;
pub mod crypto;
pub mod date;
pub mod intl;
pub mod json;
pub mod key_order;
pub mod num;
pub mod origin;
pub mod regex;
mod regex_syntax;
pub mod serde_ext;
pub mod sort;
pub mod str16;
pub mod uri;
pub mod url;

pub use key_order::KeyOrder;
pub use origin::Origin;
pub use regex::Regex;
