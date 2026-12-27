//! orq-adapter-codex-6: port of 5 TypeScript modules (see plan/PORTMAP.tsv): the Codex adapter itself (`index.ts`), its event queue, its native
//! fork, the context windows of its models and its launch in a box. The session is in `orq-adapter-codex-5`; the scripted mock server and the
//! seam the adapter's tests run on are in `-7`.
//!
//! **Who holds whom.** The host holds the adapter; the adapter holds its sessions. What a session calls back (`app_context`, `on_closed`) and
//! the host's abort listener hold a `Weak` of the adapter; `emit` holds only the context and the event queue, so a late row still lands.
pub mod agent_host {
    pub mod adapters {
        pub mod codex;
    }
}
