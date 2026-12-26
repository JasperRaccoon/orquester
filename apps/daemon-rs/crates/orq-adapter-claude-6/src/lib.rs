//! orq-adapter-claude-6: port of 2 TypeScript modules (see plan/PORTMAP.tsv): the Claude adapter itself (`index.ts`) and the projection of a
//! native transcript into runtime events. The session is in `orq-adapter-claude-5`.
//!
//! **Who holds whom.** The host holds the adapter; the adapter holds its sessions. What a session calls back (`on_closed`,
//! `on_usage_limits_stale`) and the host's abort listener hold a `Weak` of the adapter; a session's `emit` holds the event queue.
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-1` … `-5`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude;
    }
}
