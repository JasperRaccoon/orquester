//! orq-adapter-opencode-5: port of 2 TypeScript modules (see plan/PORTMAP.tsv): the OpenCode adapter itself (`index.ts`) and its native fork.
//! The thread session is in `orq-adapter-opencode-4`, the server pool in `-3`, the snapshot and the mock peer in `-2`, the wire in `-1`.
//!
//! **Who holds whom.** The host holds the adapter; the adapter holds its pool and its sessions. What those call back (the pool's `on_release`, a
//! session's `emit` and `on_closed`, the host's abort listener, the event stream's recycle check) holds a `Weak` of the adapter.
pub mod agent_host {
    pub mod adapters {
        pub mod opencode;
    }
}
