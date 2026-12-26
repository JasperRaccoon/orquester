//! orq-agent-host-index-1: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the thread index, the thread event stream with the host-local routes, and the doubles for agent CLIs in boxes.
pub mod agent_host {
    pub mod boxes {
        pub mod testing;
    }
    pub mod index;
    pub mod server {
        pub mod extra_routes;
        pub mod stream;
    }
}
