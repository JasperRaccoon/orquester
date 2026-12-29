//! orq-adapter-codex-2: port of 123 TypeScript modules (see plan/PORTMAP.tsv): the rest of the types of `codex
//! app-server` that this program uses, and `meta.rs`, its methods. Two scripts write them; do not edit them by hand:
//! `node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-2` (generated/protocol) and
//! `node crates/orq-adapter-codex-2/generate-meta.mjs` (generated/meta.rs).
//!
//! `orq-adapter-codex-1` says how the types read a frame. `protocol` and `protocol::v2` here also re-export its types, so
//! every type is reachable from this crate.

pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod generated {
                pub mod meta;
                pub mod protocol;
            }
        }
    }
}

#[cfg(test)]
mod frames_test;
