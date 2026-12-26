//! orq-adapter-antigravity-1: port of 4 TypeScript modules (see plan/PORTMAP.tsv): the Antigravity (`agy acp`) adapter, its session, its event
//! mapping and its model catalogue. The ACP peer and connection are Grok's (`orq-adapter-grok-1`, `-3`); the event queue is Codex's.
//!
//! **Who holds whom.** The host holds the adapter; the adapter holds its sessions. The adapter's callbacks into itself (the host's abort
//! listener, a session's `on_exit`) hold a `Weak`. The connection's own `on_exit` holds the session strongly and is taken when it is called, so
//! a session lives until its CLI's exit was reported; every other callback a session registers holds a `Weak`, or only its events.
pub mod agent_host {
    pub mod adapters {
        pub mod antigravity;
    }
    /// The module under test is `orq-agent-host-orchestration-1`'s; its test also drives the Codex and Grok adapters' session tools.
    #[cfg(test)]
    mod boxes {
        mod mcp_plan_test;
    }
}
