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

pub mod api_pkg;

// `gate.mjs`, held to this crate's identity path and ticket parameter.
#[cfg(test)]
#[path = "devices/direct/gate_test.rs"]
mod gate_test;
