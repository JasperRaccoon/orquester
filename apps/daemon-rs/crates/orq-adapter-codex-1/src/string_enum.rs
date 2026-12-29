//! The generated unions of string literals: `rt::string_enum!` with a default, which `lenient.rs` reads an odd value as.
#[doc(hidden)]
pub use ::rt as __rt;

/// A TS union of string literals that comes off the wire: any other string is kept in `Other`.
#[macro_export]
macro_rules! string_enum {
    ($(#[$meta:meta])* pub enum $name:ident { $($variant:ident = $text:literal,)+ }) => {
        $crate::__rt::string_enum! { $(#[$meta])* pub enum $name { $($variant = $text),+ , ..Other } }
        impl From<&str> for $name {
            fn from(text: &str) -> Self {
                Self::from_name(text)
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::Other(String::new())
            }
        }
    };
}

/// A TS union of string literals that tells one object shape from another: any other string is an error.
#[macro_export]
macro_rules! literal_enum {
    ($(#[$meta:meta])* pub enum $name:ident { $first:ident = $first_text:literal, $($variant:ident = $text:literal,)* }) => {
        $crate::__rt::string_enum! { $(#[$meta])* pub enum $name { $first = $first_text $(, $variant = $text)* } }
        impl Default for $name {
            fn default() -> Self {
                Self::$first
            }
        }
    };
}
