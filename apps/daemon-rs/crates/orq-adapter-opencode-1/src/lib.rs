//! orq-adapter-opencode-1: port of 8 TypeScript modules (see plan/PORTMAP.tsv): Codex's capabilities and probe, and OpenCode's HTTP
//! client, routes, permission rules, session tools, frame normaliser and history replay.
pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod capabilities;
            pub mod probe;
        }
        pub mod opencode {
            pub mod history;
            pub mod http;
            pub mod normalize;
            pub mod routes;
            pub mod ruleset;
            pub mod session_tools;
        }
    }
}
