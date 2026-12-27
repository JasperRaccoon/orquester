//! orq-api-1: port of 3 TypeScript modules (see plan/PORTMAP.tsv).

/// A closed TS string union as a `Copy` enum: serde by its strings, `ALL` in declaration order, `as_str`, `parse`
/// and `from_value` (the narrowing of an `unknown`).
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name { $($(#[$variant_meta])* #[serde(rename = $text)] $variant),+ }
        impl $name {
            /// Every value, in the TS union's order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The TS string.
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
            /// The value a string names.
            pub fn parse(text: &str) -> Option<$name> {
                match text { $($text => Some($name::$variant),)+ _ => None }
            }
            /// The value a loosely read JSON value names; `None` for anything but one of the strings.
            pub fn from_value(value: &serde_json::Value) -> Option<$name> {
                value.as_str().and_then($name::parse)
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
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
