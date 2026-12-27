//! Unions of string literals.

/// An enum of a TypeScript union of string literals: `as_str`, `parse`, `Display`, and serde as the string.
macro_rules! string_union {
    ($(#[$meta:meta])* $Name:ident { $($Variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $Name {
            $(#[serde(rename = $text)] $Variant),+
        }
        impl $Name {
            /// Every member, in the declared order.
            pub const ALL: &[$Name] = &[$($Name::$Variant),+];
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($Name::$Variant => $text),+
                }
            }
            /// The member of that text, if it is one.
            pub fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|m| m.as_str() == text)
            }
        }
        impl std::fmt::Display for $Name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use string_union;
