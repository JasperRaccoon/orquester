//! orq-knowledge-linking-1: port of 18 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/`: the seams between its modules, the runtime install, the myKG child with its inbox and worker chats, the graph routes. The
/// rest is in `orq-knowledge-transfer-1`, `orq-knowledge-search-{1,2,3}`, `orq-knowledge-linking-2` and `orq-knowledge-1`.
pub mod knowledge {
    pub mod install {
        pub mod installer;
        pub mod overlay;
        pub mod pins;
        pub mod runtime;
        pub mod testing;
        pub mod updater;
    }
    pub mod linking {
        pub mod context;
        pub mod inbox;
        pub mod mykg_config;
        pub mod mykg_files;
        pub mod runner;
        pub mod testing;
        pub mod workers;
    }
    pub mod ports;
    pub mod routes_graphs;
    pub mod store {
        pub mod errors;
        pub mod fs;
        pub mod validate;
    }
}
