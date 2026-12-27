//! orq-api-5: port of 13 TypeScript modules (see plan/PORTMAP.tsv).

/// `Default` of a string union: what a missing field reads as.
macro_rules! default_is {
    ($name:ident::$variant:ident) => {
        impl Default for $name {
            fn default() -> Self {
                $name::$variant
            }
        }
    };
}
/// TS `interface A extends B`: `A` derefs to its flattened `B` field.
macro_rules! extends {
    ($name:ident.$field:ident: $base:ident) => {
        impl std::ops::Deref for $name {
            type Target = $base;
            fn deref(&self) -> &$base {
                &self.$field
            }
        }
        impl std::ops::DerefMut for $name {
            fn deref_mut(&mut self) -> &mut $base {
                &mut self.$field
            }
        }
    };
}

pub mod api_pkg;

// `gate.mjs`, held to this crate's identity path and ticket parameter.
#[cfg(test)]
#[path = "devices/direct/gate_test.rs"]
mod gate_test;
