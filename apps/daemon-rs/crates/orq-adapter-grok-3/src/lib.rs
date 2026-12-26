//! orq-adapter-grok-3: port of 11 TypeScript modules (see plan/PORTMAP.tsv): the Grok adapter's child process, launch, probe, approvals,
//! questions, MCP Apps, prompt queue and session. The ACP catalog and the readers are in `orq-adapter-grok-1`, the normaliser in `-2`,
//! the adapter itself (`index.ts`) in `orq-html-preview-1`.
//!
//! **Who holds whom.** The child's exit watcher holds the [`AcpConnection`](agent_host::adapters::grok::acp::connection::AcpConnection),
//! whose `on_exit` may hold the [`GrokSession`](agent_host::adapters::grok::session::GrokSession) strongly: a session lives until its
//! CLI's exit was reported, whoever dropped it. `on_exit` is taken when it is called, which breaks the cycle. Every other callback the
//! session registers (peer handlers, wake host, held frames) holds a `Weak`.
pub mod agent_host {
    pub mod adapters {
        pub mod grok {
            pub mod acp {
                pub mod connection;
                pub mod redact;
            }
            pub mod box_launch;
            pub mod launch;
            pub mod mcp_apps;
            pub mod permissions;
            pub mod probe;
            pub mod profile_launch;
            pub mod prompt_queue;
            pub mod questions;
            pub mod session;
        }
    }
}
