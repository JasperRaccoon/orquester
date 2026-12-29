//! orq-api-1: port of 3 TypeScript modules (see plan/PORTMAP.tsv).

/// [`rt::string_enum!`] with `parse`, `from_value` (the narrowing of an `unknown`) and `AsRef<str>`.
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        rt::string_enum! { $(#[$meta])* pub enum $name { $($(#[$variant_meta])* $variant = $text),+ } }
        impl $name {
            /// The value a string names.
            pub fn parse(text: &str) -> Option<$name> {
                $name::from_name(text)
            }
            /// The value a loosely read JSON value names; `None` for anything but one of the strings.
            pub fn from_value(value: &serde_json::Value) -> Option<$name> {
                value.as_str().and_then($name::parse)
            }
        }
        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }
    };
}

pub mod api_pkg;
