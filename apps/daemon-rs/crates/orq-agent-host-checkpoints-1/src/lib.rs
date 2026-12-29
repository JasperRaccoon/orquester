//! orq-agent-host-checkpoints-1: port of 14 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the checkpoint service. `checkpoints/{git,box_git}` are in `orq-agent-host-orchestration-1`.
pub mod agent_host {
    pub mod checkpoints;
}
/// `src/plugins/`: the catalog, the errors, the updater seam and the ts-rust engines. The service, its routes and the ts-rust updater are in
/// `orq-html-preview-1`.
pub mod plugins {
    pub mod catalog;
    pub mod errors;
    pub mod install_step;
    pub mod testing;
    pub mod ts_rust {
        pub mod box_tooling;
        pub mod installer;
        pub mod preload;
    }
    pub mod updater;
}
