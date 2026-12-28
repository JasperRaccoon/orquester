//! orq-adapter-codex-1: port of 300 TypeScript modules (see plan/PORTMAP.tsv): most of the types of `codex app-server`
//! that this program uses. `generate.mjs` writes the modules under `generated/protocol`; do not edit those by hand.
//! The others are written the same way: `node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-2` (and `-3`,
//! with its barrels); those crates need `indexmap.workspace = true` and a `pub mod` chain like the one below.
//!
//! How they read a frame. The daemon never validates one (TS only casts), so these types are lenient:
//! - an absent field, and one that does not read as its type, is the type's default (`lenient.rs`); `T | null` cannot tell
//!   an absent key from `null`;
//! - a string union keeps a value it does not know in `Unrecognized(String)`, an object union in `Unrecognized(Value)`;
//! - a key this build does not know is dropped, except in the types that are passed on as they came (`extra`).
//!
//! Every struct is `Default`, so a request is `ThreadStartParams { cwd: Some(Some(dir)), ..Default::default() }`:
//! `x?: T | null` is `Option<Option<T>>`, `None` leaves the key out and `Some(None)` writes `null`.
#[macro_use]
mod string_enum;
#[doc(hidden)]
pub use string_enum::__serde;
#[doc(hidden)]
pub mod lenient;

pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod generated {
                pub mod protocol;
            }
        }
    }
}

#[cfg(test)]
mod frames_test;
