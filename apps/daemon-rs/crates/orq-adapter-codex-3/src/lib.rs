//! orq-adapter-codex-3: port of 26 TypeScript modules (see plan/PORTMAP.tsv): the Codex adapter's transport, decisions, goal and
//! usage trackers, OpenCode's wire shapes and session state, and `agent-isolation/`.
//!
//! `generated/protocol` is written by `node crates/orq-adapter-codex-1/generate.mjs orq-adapter-codex-3`; do not edit it by hand.
//! `generated::{protocol, protocol::v2}` here is the whole protocol, re-exporting the halves of `orq-adapter-codex-1` and `-2`.
pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod decisions;
            pub mod generated;
            pub mod goal;
            pub mod protocol;
            pub mod usage;
        }
        pub mod opencode {
            pub mod protocol;
            pub mod state;
            pub mod testing {
                pub mod woken;
            }
        }
    }
}
pub mod agent_isolation;
