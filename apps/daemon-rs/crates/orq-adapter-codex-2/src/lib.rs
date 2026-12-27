//! orq-adapter-codex-2: port of 365 TypeScript modules (see plan/PORTMAP.tsv): the second half of the types `codex
//! app-server generate-ts` writes, and `meta.rs`, the method catalogue. Two scripts write them; do not edit them by hand:
//! `node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-2` (generated/protocol) and
//! `node crates/orq-adapter-codex-2/generate-meta.mjs` (generated/meta.rs).
//!
//! `orq-adapter-codex-1` says how the types read a frame. `protocol` and `protocol::v2` here also re-export its half, so
//! every type but the unions of `orq-adapter-codex-3` is reachable from this crate.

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
