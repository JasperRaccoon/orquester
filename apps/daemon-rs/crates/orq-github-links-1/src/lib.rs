//! orq-github-links-1: port of 4 TypeScript modules (see plan/PORTMAP.tsv): GitHub link previews, the OpenCode CLI fallback
//! inventory and the OpenCode runtime's promise utilities.
pub mod agent_host {
    pub mod adapters {
        pub mod opencode {
            pub mod cli_inventory;
            pub mod util;
        }
    }
}
pub mod github_links {
    pub mod routes;
    pub mod service;
}
